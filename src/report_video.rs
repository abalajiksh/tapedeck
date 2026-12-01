//! A report mixdown as an MP4: the frames drawn here, encoded to H.264 by
//! `rusty_h264` and wrapped by `muxide`, all inside this binary.
//!
//! **Every instance can export a video.** Until v0.135.3 the encoding was an
//! `ffmpeg` with libx264 found at run time, and a host without one played the
//! mixdown but offered no download. Both crates are pure Rust with no build
//! script, so the arm64 cross-build and the glibc floor are untouched, and
//! the encoder picks its SIMD path (SSE2/AVX2/NEON) at run time.
//!
//! What the Pi 4B measurement (2026-11-10) decided, still true:
//!
//! * A frame is **redrawn from SVG**, not composited — 62 ms against 93 ms.
//! * **Draw less**: a frame whose SVG is byte-identical to the one before is
//!   handed on again without being rasterised, and a mixdown is mostly held
//!   frames. A held frame is not converted or encoded again either: its
//!   sample in the MP4 simply lasts longer.
//!
//! What the Pi 4B measurement of 2026-12-01 added: since the encoder moved in
//! here, **encoding, not drawing, was the expensive part** — 124 ms a frame
//! at the `Balanced` preset against about 62 ms to draw one. The encoder is
//! `Fast` now (75 ms); see [`write_mp4`]. AV1 was measured too and is not
//! worth it on a Pi: rav1e at its fastest took about 1,050 ms a frame.
//! * The Pi's hardware encoder was no faster and made files three times the
//!   size, so there is one encoder and no probing for another.
//!
//! One render runs at a time on the whole instance: two drawing threads at
//! most and one encoding thread, so a household Pi keeps a core for the
//! engine tick while somebody exports their year.
//!
//! The video has no sound yet. `muxide` already writes AAC and Opus tracks,
//! so a soundtrack is a second track here, not a new container.

use std::collections::HashMap;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::report_image::mixdown::Mixdown;

/// How long a finished video is kept before it is deleted.
const KEEP: Duration = Duration::from_secs(60 * 60);
/// Finished videos kept per user; the oldest goes first.
const KEEP_PER_USER: usize = 3;

/// The constant quantiser every frame is coded at: lower is sharper and
/// larger. Chosen against the libx264 `-crf 20` output it replaced; see
/// [`write_mp4`].
const QP: u8 = 22;
/// An IDR at most this many frames apart, as x264's default keyint. A
/// mixdown is short and mostly held frames, so a closer one only adds size.
const GOP: u32 = 250;
/// Frames drawn but not yet encoded. Bounds the memory a slow encoder can
/// make the drawing threads pile up: 1080×1920 RGBA is 8 MB a frame.
const IN_FLIGHT: usize = 4;

/// The pictures a mixdown's frames may draw: each `href` in the mixdown mapped to
/// a small PNG already cropped and sized for it.
pub type Images = HashMap<String, Arc<Vec<u8>>>;

/// The largest picture, per side, that will be decoded at all. A cover is a
/// few hundred pixels across; this is only a ceiling on what a hostile or
/// absurd file can make the decoder allocate (4096² is 64 MB of RGBA).
const MAX_SIDE: u32 = 4096;

/// The picture formats a frame can draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Png,
    Jpeg,
    Gif,
    Webp,
}

fn le16(b: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_le_bytes([*b.get(at)?, *b.get(at + 1)?]) as u32)
}

/// What kind of picture these bytes are and how big, read from the header
/// alone — before anything is decoded, so that a file claiming an absurd
/// size is refused without the decoder ever allocating for it.
///
/// PNG, JPEG, GIF and WebP: what covers and portraits arrive as (Plex and
/// Jellyfin hand out WebP, and a pasted portrait can be anything). Each
/// states its size somewhere fixed; a format that is none of these is not
/// drawn.
fn sniff(bytes: &[u8]) -> Option<(Format, u32, u32)> {
    if bytes.len() > 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") && &bytes[12..16] == b"IHDR" {
        let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        return Some((Format::Png, w, h));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        // The logical screen. An animated one draws its first frame.
        return Some((Format::Gif, le16(bytes, 6)?, le16(bytes, 8)?));
    }
    if bytes.len() > 30 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        let (w, h) = match &bytes[12..16] {
            // Lossy: a frame tag, the start code, then 14 bits each.
            b"VP8 " if bytes[23..26] == [0x9D, 0x01, 0x2A] => {
                (le16(bytes, 26)? & 0x3FFF, le16(bytes, 28)? & 0x3FFF)
            }
            // Lossless: a signature byte, then 14 bits of each, less one.
            b"VP8L" if bytes[20] == 0x2F => {
                let bits = u32::from_le_bytes(bytes[21..25].try_into().ok()?);
                ((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1)
            }
            // Extended (alpha, animation): the canvas, 24 bits each, less one.
            b"VP8X" => {
                let w = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]) + 1;
                let h = u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]) + 1;
                (w, h)
            }
            _ => return None,
        };
        return Some((Format::Webp, w, h));
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        // Walk the segments to the frame header, which carries the size.
        let mut i = 2;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                return None;
            }
            let marker = bytes[i + 1];
            if marker == 0xFF {
                i += 1;
                continue;
            }
            let frame = (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
            if frame {
                let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
                return Some((Format::Jpeg, w, h));
            }
            let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if len < 2 {
                return None;
            }
            i += 2 + len;
        }
    }
    None
}

fn kind(bytes: Arc<Vec<u8>>) -> Option<usvg::ImageKind> {
    match sniff(&bytes)? {
        (_, w, h) if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE => None,
        (Format::Png, ..) => Some(usvg::ImageKind::PNG(bytes)),
        (Format::Jpeg, ..) => Some(usvg::ImageKind::JPEG(bytes)),
        (Format::Gif, ..) => Some(usvg::ImageKind::GIF(bytes)),
        (Format::Webp, ..) => Some(usvg::ImageKind::WEBP(bytes)),
    }
}

/// usvg options that resolve an `<image>` from `images` and from nowhere
/// else.
///
/// **The default resolver reads the href as a path on this machine.** A mixdown
/// puts addresses from the database into `href`s, so with the default a
/// stored value naming a local file would be read and painted into
/// somebody's video. Here an href either is one of the prepared pictures or
/// draws nothing, and a `data:` URL draws nothing either.
fn options(fontdb: &Arc<fontdb::Database>, images: &Arc<Images>) -> usvg::Options<'static> {
    let images = images.clone();
    let mut opt = usvg::Options {
        fontdb: fontdb.clone(),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(move |href, _| images.get(href).cloned().and_then(kind)),
        },
        ..Default::default()
    };
    opt.font_family = crate::report_image::fonts::BODY.to_string();
    opt
}

/// Turn a fetched picture into what a frame draws: cropped to a square that
/// fills `side` pixels, as a PNG.
///
/// Done once per picture so that a frame decodes a few hundred pixels rather
/// than a 1200-pixel cover thirty times a second. `None` for anything that
/// is not a PNG, JPEG, GIF or WebP of a sane size, or that does not decode — the
/// lettered tile underneath is then what the video shows.
pub fn prepare(bytes: Vec<u8>, side: u32) -> Option<Vec<u8>> {
    let side = side.clamp(16, 1024);
    let mut one = Images::new();
    one.insert("p".into(), Arc::new(bytes));
    let fontdb = Arc::new(fontdb::Database::new());
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{side}" height="{side}"><image href="p" width="{side}" height="{side}" preserveAspectRatio="xMidYMid slice"/></svg>"#
    );
    let tree = usvg::Tree::from_str(&svg, &options(&fontdb, &Arc::new(one))).ok()?;
    let mut px = tiny_skia::Pixmap::new(side, side)?;
    resvg::render(&tree, tiny_skia::Transform::identity(), &mut px.as_mut());
    // A file that claimed to be a picture and did not decode leaves the
    // pixmap untouched; an empty square is not a cover.
    if px.pixels().iter().all(|p| p.alpha() == 0) {
        return None;
    }
    px.encode_png().ok()
}

fn draw(
    svg: &str,
    fontdb: &Arc<fontdb::Database>,
    images: &Arc<Images>,
    w: u32,
    h: u32,
) -> Result<tiny_skia::Pixmap, String> {
    let opt = options(fontdb, images);
    let tree =
        usvg::Tree::from_str(svg, &opt).map_err(|e| format!("a frame is not valid SVG: {e}"))?;
    let mut px = tiny_skia::Pixmap::new(w, h).ok_or("could not allocate a frame")?;
    resvg::render(&tree, tiny_skia::Transform::identity(), &mut px.as_mut());
    Ok(px)
}

/// Draw every frame of `mixdown` and encode it to `out`. Returns the file size.
///
/// **Blocking and long** (tens of seconds on a Pi): run it on
/// `spawn_blocking`. `done` is advanced as frames are handed to the encoder.
///
/// Drawing and encoding overlap: frames go to an encoding thread through a
/// channel [`IN_FLIGHT`] deep. A held frame is the same `Arc` sent again.
pub fn encode(
    mixdown: &Mixdown,
    images: &Arc<Images>,
    out: &Path,
    done: &AtomicU32,
) -> Result<u64, String> {
    let (w, h, fps) = (mixdown.width, mixdown.height, mixdown.fps);
    let total = mixdown.frames();
    if total == 0 {
        return Err("the mixdown has no frames".into());
    }

    let file = std::fs::File::create(out).map_err(|e| format!("could not write the video: {e}"))?;
    let (tx, rx) = std::sync::mpsc::sync_channel::<Arc<Vec<u8>>>(IN_FLIGHT);
    let encoder = std::thread::Builder::new()
        .name("mixdown-encode".into())
        .spawn(move || write_mp4(rx, BufWriter::new(file), w, h, fps))
        .map_err(|e| format!("could not start the encoder: {e}"))?;

    let fontdb = Arc::new(crate::report_image::fonts::db().clone());
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .saturating_sub(2)
        .clamp(1, 2);

    let fed = (|| -> Result<(), String> {
        let mut prev_svg = String::new();
        let mut prev_px: Option<Arc<Vec<u8>>> = None;
        let mut f = 0u32;
        while f < total {
            let n = (workers as u32).min(total - f);
            let svgs: Vec<String> = (f..f + n)
                .map(|i| {
                    let ms = (i as u64 * 1000 / fps as u64) as u32;
                    let (scene, t) = mixdown.locate(ms);
                    mixdown.frame_svg(scene, t)
                })
                .collect();
            // A frame identical to the one before it is not drawn again.
            let fresh: Vec<bool> = svgs
                .iter()
                .enumerate()
                .map(|(k, s)| *s != if k == 0 { prev_svg.as_str() } else { svgs[k - 1].as_str() })
                .collect();

            let drawn: Vec<Option<Result<tiny_skia::Pixmap, String>>> = std::thread::scope(|sc| {
                let handles: Vec<_> = svgs
                    .iter()
                    .zip(&fresh)
                    .map(|(svg, fresh)| {
                        let fontdb = &fontdb;
                        fresh.then(|| sc.spawn(move || draw(svg, fontdb, images, w, h)))
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.map(|h| h.join().unwrap_or_else(|_| Err("a frame panicked".into()))))
                    .collect()
            });

            for px in drawn {
                if let Some(px) = px {
                    prev_px = Some(Arc::new(px?.take()));
                }
                let frame = prev_px.clone().ok_or("the first frame was not drawn")?;
                tx.send(frame).map_err(|_| "the encoder stopped".to_string())?;
                done.fetch_add(1, Ordering::Relaxed);
            }
            prev_svg = svgs.into_iter().next_back().unwrap_or_default();
            f += n;
        }
        Ok(())
    })();
    drop(tx);

    // The encoder's own error explains a refused send better than the send.
    encoder.join().unwrap_or_else(|_| Err("the encoder panicked".into()))?;
    fed?;
    std::fs::metadata(out).map(|m| m.len()).map_err(|e| format!("no video was written: {e}"))
}

/// The encoding thread: RGBA frames in, an MP4 out.
///
/// Settings, against the libx264 `veryfast -crf 20` this replaced:
///
/// * **Constant QP**, not a bitrate: QP 22 measured 55.6 dB PSNR against its
///   own input on the sample year, where x264 at crf 20 measured 55.2 dB, at
///   about 1.8× the size (1.5 MB for the year). A video is shared, not
///   archived, and quality is the part people see.
/// * **The `Fast` preset** (integer-pel motion, cheap mode decisions), not the
///   crate's default `Balanced`. Measured on the Pi 4B on a Cassette mixdown's
///   496 stored frames (2026-12-01): 75 ms a frame against 124, for a file 15%
///   larger (2.71 MB against 2.36) at 53.7 dB against 55.6 — well past what
///   anyone sees, and 40% off the slowest step of a video made on a Pi.
///   CABAC stays on: turning it off was faster still but grew the file by
///   half again.
/// * **A held frame is not coded again.** About half a mixdown's frames are
///   the frame before; the MP4 lets one sample last as long as the hold
///   (variable frame rate, as a phone's camera writes), which halves the
///   encoding — the one step here that grows with the length.
/// * **One frame in, one access unit out.** Lookahead, mb-tree, scene-cut
///   detection and B-frames all hold frames back and then hand out several
///   access units in one buffer; with them off, each frame's bytes are that
///   frame's sample in the MP4.
/// * **BT.601, limited range**, untagged: what ffmpeg's `rgba → yuv420p`
///   conversion wrote, so a video looks as the old ones did.
/// * Level 4.0: 1080×1920 is 8,160 macroblocks a frame, at 30 a second.
fn write_mp4<W: std::io::Write>(
    rx: std::sync::mpsc::Receiver<Arc<Vec<u8>>>,
    sink: W,
    w: u32,
    h: u32,
    fps: u32,
) -> Result<(), String> {
    use muxide::api::{MuxerBuilder, VideoCodec};
    use rusty_h264_common::YuvPlanes;
    use rusty_h264_encoder::{Encoder, EncoderConfig, Preset};
    use yuv::{
        YuvChromaSubsampling, YuvConversionMode, YuvPlanarImageMut, YuvRange, YuvStandardMatrix,
    };

    let mut cfg = EncoderConfig::new(w as usize, h as usize);
    cfg.preset = Preset::Fast;
    cfg.qp = QP;
    cfg.bitrate = 0;
    cfg.gop_size = GOP;
    cfg.framerate = fps as f32;
    cfg.level_idc = 40;
    cfg.mbtree = false;
    cfg.lookahead = 0;
    cfg.scenecut = 0;
    cfg.bframes = 0;
    let mut enc =
        Encoder::new(cfg).map_err(|e| format!("the encoder refused its settings: {e}"))?;
    let mut mux = MuxerBuilder::new(sink)
        .video(VideoCodec::H264, w, h, fps as f64)
        .with_fast_start(true)
        .build()
        .map_err(|e| format!("could not start the MP4: {e}"))?;

    let mut yuv = YuvPlanarImageMut::<u8>::alloc(w, h, YuvChromaSubsampling::Yuv420);
    // Codes what is in `yuv` as frame `n`'s sample.
    let mut put = |yuv: &YuvPlanarImageMut<u8>, n: u64| -> Result<(), String> {
        let planes = YuvPlanes::new(
            w as usize,
            h as usize,
            yuv.y_plane.borrow(),
            yuv.u_plane.borrow(),
            yuv.v_plane.borrow(),
            yuv.y_stride as usize,
            yuv.u_stride as usize,
        )
        .ok_or("a frame's planes do not fit its size")?;
        let au = enc.encode_planes(&planes).map_err(|e| format!("a frame did not encode: {e}"))?;
        if au.is_empty() {
            return Err("the encoder held a frame back".into());
        }
        mux.write_video(n as f64 / fps as f64, &au, is_idr(&au))
            .map_err(|e| format!("the MP4 refused frame {n}: {e}"))
    };

    // Kept alive so its address cannot be reused: `ptr_eq` against it is then
    // exactly "the drawing side sent the held frame again".
    let mut last: Option<Arc<Vec<u8>>> = None;
    // The index of the last frame written as a sample, and of the last frame.
    let (mut written, mut n) = (None::<u64>, 0u64);
    for rgba in rx {
        if !last.as_ref().is_some_and(|l| Arc::ptr_eq(l, &rgba)) {
            yuv::rgba_to_yuv420(
                &mut yuv,
                &rgba,
                w * 4,
                YuvRange::Limited,
                YuvStandardMatrix::Bt601,
                YuvConversionMode::Balanced,
            )
            .map_err(|e| format!("a frame did not convert: {e}"))?;
            last = Some(rgba);
            put(&yuv, n)?;
            written = Some(n);
        }
        n += 1;
    }
    // A sample lasts until the next one starts, and the last one as long as
    // the gap before it. So the stream ends on two adjacent frames of the
    // final hold, which puts the end exactly at `n` frames.
    if let Some(at) = written {
        let end = n - 1;
        if at < end {
            if at < end - 1 {
                put(&yuv, end - 1)?;
            }
            put(&yuv, end)?;
        }
    }
    let tail = enc.try_flush().map_err(|e| format!("the encoder did not finish: {e}"))?;
    if !tail.is_empty() {
        return Err("the encoder held frames back to the end".into());
    }
    mux.finish().map_err(|e| format!("the MP4 did not finish: {e}"))
}

/// Whether an Annex-B access unit holds an IDR slice (NAL type 5). Emulation
/// prevention keeps `00 00 01` out of NAL payloads, so a start code is a
/// start code.
fn is_idr(au: &[u8]) -> bool {
    au.windows(4).any(|b| b[..3] == [0, 0, 1] && b[3] & 0x1F == 5)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Queued,
    Rendering,
    Done,
    Failed,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Queued => "queued",
            Phase::Rendering => "rendering",
            Phase::Done => "done",
            Phase::Failed => "failed",
        }
    }
}

/// One export, as its owner sees it.
#[derive(Clone, Debug)]
pub struct Job {
    pub id: String,
    pub user_id: i64,
    /// A filename stem: the period, reduced to letters, digits and dashes.
    pub stem: String,
    pub phase: Phase,
    pub frames_total: u32,
    pub frames_done: Arc<AtomicU32>,
    pub path: PathBuf,
    pub bytes: u64,
    /// Why it failed, in words fit to show.
    pub error: Option<String>,
    started: Instant,
}

/// Every export this instance knows about. In memory on purpose: a video is
/// regenerable from the himixdown in under two minutes, so a restart losing the
/// list loses nothing a second click does not bring back.
#[derive(Clone)]
pub struct VideoJobs {
    jobs: Arc<Mutex<HashMap<String, Job>>>,
    /// One render at a time on the whole instance.
    gate: Arc<tokio::sync::Semaphore>,
    dir: PathBuf,
}

impl Default for VideoJobs {
    fn default() -> Self {
        VideoJobs {
            jobs: Default::default(),
            gate: Arc::new(tokio::sync::Semaphore::new(1)),
            // The temp dir, not the uploads dir: uploads are user data and
            // these are not. Per process, so two instances on one host (the
            // Pi and a test binary) cannot collect each other's files.
            dir: std::env::temp_dir().join(format!("tapedeck-video-{}", std::process::id())),
        }
    }
}

impl VideoJobs {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Job>> {
        self.jobs.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The caller's job, or `None` — also for somebody else's id, which is
    /// indistinguishable from one that never existed.
    pub fn get(&self, id: &str, user_id: i64) -> Option<Job> {
        self.lock().get(id).filter(|j| j.user_id == user_id).cloned()
    }

    /// The export this user already has in flight, if any.
    pub fn active(&self, user_id: i64) -> Option<Job> {
        self.lock()
            .values()
            .find(|j| j.user_id == user_id && matches!(j.phase, Phase::Queued | Phase::Rendering))
            .cloned()
    }

    /// Forget finished exports that are old, or beyond what one user keeps,
    /// and delete their files.
    fn prune(&self, user_id: i64) {
        let mut jobs = self.lock();
        let mut gone: Vec<String> = jobs
            .values()
            .filter(|j| {
                matches!(j.phase, Phase::Done | Phase::Failed) && j.started.elapsed() > KEEP
            })
            .map(|j| j.id.clone())
            .collect();
        let mut mine: Vec<&Job> = jobs
            .values()
            .filter(|j| j.user_id == user_id && matches!(j.phase, Phase::Done | Phase::Failed))
            .collect();
        mine.sort_by_key(|j| std::cmp::Reverse(j.started));
        gone.extend(mine.iter().skip(KEEP_PER_USER - 1).map(|j| j.id.clone()));
        for id in gone {
            if let Some(j) = jobs.remove(&id) {
                let _ = std::fs::remove_file(&j.path);
            }
        }
    }

    /// Queue an export and start it in the background. Returns at once.
    pub fn start(&self, user_id: i64, stem: String, mixdown: Mixdown, images: Images) -> Job {
        self.prune(user_id);
        let id = {
            use rand::Rng;
            let mut rng = rand::rng();
            (0..16).map(|_| format!("{:02x}", rng.random::<u8>())).collect::<String>()
        };
        let job = Job {
            id: id.clone(),
            user_id,
            stem,
            phase: Phase::Queued,
            frames_total: mixdown.frames(),
            frames_done: Arc::new(AtomicU32::new(0)),
            path: self.dir.join(format!("{id}.mp4")),
            bytes: 0,
            error: None,
            started: Instant::now(),
        };
        self.lock().insert(id.clone(), job.clone());

        let this = self.clone();
        let (path, done) = (job.path.clone(), job.frames_done.clone());
        tokio::spawn(async move {
            let set = |f: &dyn Fn(&mut Job)| {
                if let Some(j) = this.lock().get_mut(&id) {
                    f(j);
                }
            };
            // Waiting here is the queue: one permit, taken in arrival order.
            let Ok(_permit) = this.gate.clone().acquire_owned().await else {
                return;
            };
            set(&|j| j.phase = Phase::Rendering);
            let began = Instant::now();
            let dir = this.dir.clone();
            let result = tokio::task::spawn_blocking(move || {
                std::fs::create_dir_all(&dir).map_err(|e| format!("no room for the video: {e}"))?;
                encode(&mixdown, &Arc::new(images), &path, &done)
            })
            .await
            .unwrap_or_else(|e| Err(format!("the render stopped: {e}")));
            match result {
                Ok(bytes) => {
                    tracing::info!(
                        "🎞️ Mixdown video {id} for user {user_id}: {bytes} bytes in {:.1}s",
                        began.elapsed().as_secs_f32()
                    );
                    set(&|j| {
                        j.bytes = bytes;
                        j.phase = Phase::Done;
                    });
                }
                Err(e) => {
                    tracing::error!("Mixdown video {id} for user {user_id} failed: {e}");
                    set(&|j| {
                        j.phase = Phase::Failed;
                        j.error = Some("The video could not be made".into());
                        let _ = std::fs::remove_file(&j.path);
                    });
                }
            }
        });
        job
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report_image::{Card, Theme, Unit};

    /// Somebody else's job id answers exactly as an unknown one does.
    #[test]
    fn a_job_is_only_ever_its_owners() {
        let jobs = VideoJobs::default();
        let job = Job {
            id: "abc".into(),
            user_id: 7,
            stem: "2026".into(),
            phase: Phase::Rendering,
            frames_total: 10,
            frames_done: Default::default(),
            path: PathBuf::from("/nonexistent/abc.mp4"),
            bytes: 0,
            error: None,
            started: Instant::now(),
        };
        jobs.lock().insert("abc".into(), job);
        assert!(jobs.get("abc", 7).is_some());
        assert!(jobs.get("abc", 8).is_none());
        assert!(jobs.active(7).is_some());
        assert!(jobs.active(8).is_none());
    }

    /// A picture is prepared to the size it is drawn at, and nothing that is
    /// not a sane JPEG or PNG is decoded at all.
    #[test]
    fn a_picture_is_sized_once_and_a_bad_one_is_refused_unread() {
        let mut src = tiny_skia::Pixmap::new(300, 200).unwrap();
        src.fill(tiny_skia::Color::from_rgba8(200, 60, 40, 255));
        let png = src.encode_png().unwrap();
        assert_eq!(sniff(&png), Some((Format::Png, 300, 200)));

        let small = prepare(png.clone(), 148).expect("a real PNG is prepared");
        let out = tiny_skia::Pixmap::decode_png(&small).unwrap();
        assert_eq!((out.width(), out.height()), (148, 148), "cropped to fill the square");
        let mid = out.pixel(74, 74).unwrap();
        assert!(mid.red() > 150 && mid.alpha() == 255, "and it is the picture, not a blank");

        // A PNG header that claims a size no cover has is never handed on.
        let mut huge = png.clone();
        huge[16..20].copy_from_slice(&60_000u32.to_be_bytes());
        assert!(kind(Arc::new(huge.clone())).is_none());
        assert!(prepare(huge, 148).is_none());

        for bad in [
            &b"GIF89a"[..],
            b"<svg xmlns='http://www.w3.org/2000/svg'/>",
            b"",
            b"\xFF\xD8\xFF",
            b"RIFF\x00\x00\x00\x00WEBPVP8 ",
            b"BM\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
        ] {
            assert!(prepare(bad.to_vec(), 148).is_none());
        }
        // A baseline JPEG header: SOI, an APP0 segment, then SOF0 800x600.
        let jpeg = [
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x02,
            0x58, 0x03, 0x20, 0x03, 0x01, 0x22, 0x00,
        ];
        assert_eq!(sniff(&jpeg), Some((Format::Jpeg, 800, 600)));
    }

    /// WebP (lossy and lossless) and GIF are sized from their headers and
    /// drawn, the same as a JPEG. Media servers hand out WebP, and a video
    /// that showed lettered tiles where the browser showed covers would be a
    /// different mixdown from the one on screen.
    #[test]
    fn webp_and_gif_pictures_are_drawn_too() {
        fn hex(s: &str) -> Vec<u8> {
            (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
        }
        // 16x12 of one green, written by Pillow.
        let lossless =
            hex("524946461e000000574542505650384c110000002f0fc002000750e08214a8ff8188e87f0000");
        let lossy = hex(
            "5249464634000000574542505650382028000000b001009d012a10000c0002c04c25a00274ba0004aa00009bfc6f379ad28fff9827ebf7cf9e540000",
        );
        // The classic one-pixel GIF.
        let gif = hex("47494638396101000100800000ff00000000002c00000000010001000002024401003b");

        assert_eq!(sniff(&lossless), Some((Format::Webp, 16, 12)));
        assert_eq!(sniff(&lossy), Some((Format::Webp, 16, 12)));
        assert_eq!(sniff(&gif), Some((Format::Gif, 1, 1)));

        for (name, bytes) in [("lossless webp", lossless), ("lossy webp", lossy), ("gif", gif)] {
            let png = prepare(bytes, 64).unwrap_or_else(|| panic!("{name} was not drawn"));
            let out = tiny_skia::Pixmap::decode_png(&png).unwrap();
            assert_eq!((out.width(), out.height()), (64, 64), "{name}");
            assert_eq!(out.pixel(32, 32).unwrap().alpha(), 255, "{name} is a blank");
        }

        // An extended WebP header naming a canvas far too large is refused
        // on the header alone.
        let mut vp8x = b"RIFF\x00\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x00\x00\x00\x00".to_vec();
        vp8x.extend_from_slice(&[0xFF, 0xFF, 0x00, 0xFF, 0xFF, 0x00, 0, 0]);
        assert_eq!(sniff(&vp8x), Some((Format::Webp, 65_536, 65_536)));
        assert!(kind(Arc::new(vp8x)).is_none());
    }

    /// A frame draws a prepared picture and nothing else an `href` names: not
    /// a file on this machine, and not a `data:` URL.
    #[test]
    fn a_frame_draws_prepared_pictures_and_never_a_local_file() {
        let fontdb = Arc::new(fontdb::Database::new());
        let mut src = tiny_skia::Pixmap::new(64, 64).unwrap();
        src.fill(tiny_skia::Color::from_rgba8(10, 200, 10, 255));
        let png = src.encode_png().unwrap();
        let path = std::env::temp_dir().join(format!("tapedeck-href-{}.png", std::process::id()));
        std::fs::write(&path, &png).unwrap();

        let frame = |href: &str, images: &Arc<Images>| {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><image href="{href}" width="64" height="64"/></svg>"#
            );
            let px = draw(&svg, &fontdb, images, 64, 64).expect("draw");
            px.pixels().iter().any(|p| p.alpha() > 0)
        };
        let mut held = Images::new();
        held.insert("/api/v1/art/5".into(), Arc::new(png));
        let held = Arc::new(held);
        assert!(frame("/api/v1/art/5", &held), "a prepared picture is drawn");
        assert!(!frame(path.to_str().unwrap(), &held), "a path on this machine is not read");
        assert!(!frame("/api/v1/art/6", &held), "an href nobody prepared draws nothing");
        let _ = std::fs::remove_file(&path);
    }

    /// Frames become a fast-start MP4: `moov` before `mdat`, so a browser
    /// plays it before it has all arrived, and the first frame is an IDR. A
    /// held frame (the same `Arc` again) is no sample of its own, but the
    /// video still lasts exactly as many frames as were sent.
    #[test]
    fn frames_become_a_fast_start_mp4() {
        let (w, h) = (64u32, 48u32);
        let (tx, rx) = std::sync::mpsc::sync_channel(16);
        let mut first: Option<Arc<Vec<u8>>> = None;
        for i in 0..12u8 {
            let frame = match (&first, i % 3) {
                (Some(f), 1 | 2) => f.clone(),
                _ => {
                    let px: Vec<u8> =
                        (0..w * h).flat_map(|p| [i * 20, (p % 256) as u8, 90, 255]).collect();
                    let f = Arc::new(px);
                    first = Some(f.clone());
                    f
                }
            };
            tx.send(frame).unwrap();
        }
        drop(tx);
        let mut mp4 = Vec::new();
        write_mp4(rx, &mut mp4, w, h, 30).expect("encode");

        // Top-level boxes, in order.
        let mut boxes = Vec::new();
        let mut at = 0;
        while at + 8 <= mp4.len() {
            let size = u32::from_be_bytes(mp4[at..at + 4].try_into().unwrap()) as usize;
            boxes.push(String::from_utf8_lossy(&mp4[at + 4..at + 8]).into_owned());
            assert!(size >= 8, "a box of size {size}");
            at += size;
        }
        assert_eq!(at, mp4.len(), "the boxes add up to the file");
        let pos = |b: &str| boxes.iter().position(|x| x == b).unwrap_or_else(|| panic!("no {b}"));
        assert_eq!(pos("ftyp"), 0);
        assert!(pos("moov") < pos("mdat"), "fast start: {boxes:?}");

        // Frames 0, 3, 6 and 9 are drawn and 10 and 11 hold 9: six samples,
        // the last two adjacent so the video ends at twelve frames.
        let find = |tag: &[u8]| mp4.windows(4).position(|x| x == tag).expect("box");
        let be = |at: usize| u32::from_be_bytes(mp4[at..at + 4].try_into().unwrap());
        let stsz = find(b"stsz");
        assert_eq!(be(stsz + 12), 6, "samples");
        let mdhd = find(b"mdhd");
        let (scale, length) = (be(mdhd + 16), be(mdhd + 20));
        assert_eq!(length, scale / 30 * 12, "twelve frames long");
        let stss = find(b"stss");
        assert_eq!(be(stss + 12), 1, "the first sample is a sync sample");
    }

    #[test]
    fn an_idr_is_found_by_its_nal_type() {
        assert!(is_idr(&[0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x65, 9]));
        assert!(!is_idr(&[0, 0, 0, 1, 0x41, 1, 2, 3]));
        assert!(!is_idr(&[]));
    }

    /// Encodes the sample year for real and checks every frame was encoded.
    /// Ignored: a 1080×1920 export takes a while.
    /// `TAPEDECK_CARD_DIR=/tmp/mixdown cargo test --release -- --ignored encode_the_sample`
    #[test]
    #[ignore]
    fn encode_the_sample_year() {
        let dir = std::env::var("TAPEDECK_CARD_DIR").expect("set TAPEDECK_CARD_DIR");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let mixdown =
            Mixdown::build(&Card::sample(Unit::Year), Unit::Year, Theme::Dark, &Default::default());
        let out = Path::new(&dir).join("mixdown-year.mp4");
        let done = AtomicU32::new(0);
        let began = Instant::now();
        let bytes = encode(&mixdown, &Default::default(), &out, &done).expect("encode");
        assert_eq!(done.load(Ordering::Relaxed), mixdown.frames());
        println!(
            "{} ({bytes} bytes, {} frames, {:.1}s of video in {:.1}s)",
            out.display(),
            mixdown.frames(),
            mixdown.duration_ms() as f32 / 1000.0,
            began.elapsed().as_secs_f32()
        );
    }
}
