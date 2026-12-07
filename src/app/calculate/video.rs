//! Obamify a whole video: every frame is rearranged into the target image.
//!
//! The first frame is solved fully (like a normal image). Each following frame starts from
//! the previous frame's arrangement and only gets a short refinement, which keeps the
//! result stable over time and makes processing fast.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::util::GenerationSettings;
use super::{Pixel, SWAPS_PER_GENERATION_PER_PIXEL, make_new_img};
use crate::app::media::{self, Mp4Writer, PixelFormat, VideoReader};

pub const MAX_VIDEO_FPS: f32 = 30.0;
/// Output videos are upscaled (nearest neighbour) to roughly this size.
const OUTPUT_SIZE: u32 = 768;
/// Refinement passes for every frame after the first.
const FOLLOW_UP_GENERATIONS: usize = 14;

/// A finished obamified video, kept in memory so it can be played in the app.
pub struct VideoResult {
    /// The encoded MP4 (with audio) in a temp folder, ready to be saved.
    pub mp4: PathBuf,
    pub side: u32,
    pub fps: f32,
    /// Raw RGB frames, side*side*3 bytes each.
    pub frames: Vec<Vec<u8>>,
    /// Interleaved stereo f32 samples at AUDIO_RATE.
    pub audio: Option<Vec<f32>>,
    pub name: String,
}

pub const AUDIO_RATE: u32 = 44100;

#[derive(Clone)]
pub enum VideoStatus {
    Running {
        frame: u32,
        total_frames: u32,
        preview: Option<(u32, Vec<u8>)>,
        preview_version: u64,
    },
    Done(Arc<VideoResult>),
    Error(String),
    Cancelled,
}

pub struct VideoJobSpec {
    pub input: PathBuf,
    pub name: String,
    /// Size the source was scaled to for the crop preview (keeps the same aspect ratio).
    pub frame_size: (u32, u32),
    pub fps: f32,
    pub duration: Option<f32>,
    pub max_seconds: f32,
    pub settings: GenerationSettings,
}

pub struct VideoJob {
    pub status: Arc<Mutex<VideoStatus>>,
    pub cancel: Arc<AtomicBool>,
}

impl VideoJob {
    pub fn start(spec: VideoJobSpec) -> Self {
        let length = spec
            .duration
            .unwrap_or(spec.max_seconds)
            .min(spec.max_seconds);
        let fps = spec.fps.min(MAX_VIDEO_FPS);
        let total_frames = ((length * fps).ceil() as u32).max(1);

        let status = Arc::new(Mutex::new(VideoStatus::Running {
            frame: 0,
            total_frames,
            preview: None,
            preview_version: 0,
        }));
        let cancel = Arc::new(AtomicBool::new(false));

        std::thread::spawn({
            let status = status.clone();
            let cancel = cancel.clone();
            move || {
                let result = run(spec, fps, &status, &cancel);
                let final_status = match result {
                    Ok(Some(result)) => VideoStatus::Done(Arc::new(result)),
                    Ok(None) => VideoStatus::Cancelled,
                    Err(e) => VideoStatus::Error(e),
                };
                *status.lock().unwrap() = final_status;
            }
        });

        Self { status, cancel }
    }
}

struct FrameSolver {
    sidelen: u32,
    target_pixels: Vec<(u8, u8, u8)>,
    weights: Vec<i64>,
    proximity_importance: i64,
    /// assignments[target index] = source index
    assignments: Vec<usize>,
    /// With a placement the target depends on each frame (the rest of the frame stays as is).
    placed: Option<GenerationSettings>,
    rng: frand::Rand,
}

impl FrameSolver {
    fn new(settings: &GenerationSettings) -> Result<Self, String> {
        let (target, weights) = settings.get_target().map_err(|e| e.to_string())?;
        let target_pixels = target.pixels().map(|p| (p[0], p[1], p[2])).collect();
        let n = (settings.sidelen * settings.sidelen) as usize;
        Ok(Self {
            sidelen: settings.sidelen,
            target_pixels,
            weights,
            // same adjustment the GUI makes for image jobs
            proximity_importance: (settings.proximity_importance as f32
                / (settings.sidelen as f32 / 128.0)) as i64,
            assignments: (0..n).collect(),
            placed: settings.placement.is_some().then(|| settings.clone()),
            rng: frand::Rand::with_seed(12345),
        })
    }

    fn pixels_for(&self, source: &[(u8, u8, u8)]) -> Vec<Pixel> {
        let s = self.sidelen as usize;
        self.assignments
            .iter()
            .enumerate()
            .map(|(t, &src)| {
                let mut p = Pixel::new((src % s) as u16, (src / s) as u16, source[src], 0);
                let h = p.calc_heuristic(
                    ((t % s) as u16, (t / s) as u16),
                    self.target_pixels[t],
                    self.weights[t],
                    self.proximity_importance,
                );
                p.update_heuristic(h);
                p
            })
            .collect()
    }

    /// One generation of random local swaps. Returns the number of swaps made.
    fn generation(&mut self, pixels: &mut [Pixel], max_dist: u32) -> usize {
        let side = self.sidelen;
        let n = pixels.len();
        let mut swaps_made = 0;
        for _ in 0..SWAPS_PER_GENERATION_PER_PIXEL * n {
            let apos = self.rng.gen_range(0..n as u32) as usize;
            let ax = (apos as u32 % side) as i32;
            let ay = (apos as u32 / side) as i32;
            let md = max_dist as i32;
            let bx = (ax + self.rng.gen_range(-md..md + 1)).clamp(0, side as i32 - 1);
            let by = (ay + self.rng.gen_range(-md..md + 1)).clamp(0, side as i32 - 1);
            let bpos = by as usize * side as usize + bx as usize;

            let a_on_b = pixels[apos].calc_heuristic(
                (bx as u16, by as u16),
                self.target_pixels[bpos],
                self.weights[bpos],
                self.proximity_importance,
            );
            let b_on_a = pixels[bpos].calc_heuristic(
                (ax as u16, ay as u16),
                self.target_pixels[apos],
                self.weights[apos],
                self.proximity_importance,
            );
            if (pixels[apos].h - b_on_a) + (pixels[bpos].h - a_on_b) > 0 {
                pixels.swap(apos, bpos);
                pixels[apos].update_heuristic(b_on_a);
                pixels[bpos].update_heuristic(a_on_b);
                swaps_made += 1;
            }
        }
        swaps_made
    }

    fn solve(
        &mut self,
        frame: &image::RgbImage,
        source: &[(u8, u8, u8)],
        first: bool,
        cancel: &AtomicBool,
    ) -> Vec<u8> {
        if let Some(settings) = &self.placed {
            if let Ok((target, weights)) = settings.get_target_for_source(frame) {
                self.target_pixels = target.pixels().map(|p| (p[0], p[1], p[2])).collect();
                self.weights = weights;
            }
        }
        let mut pixels = self.pixels_for(source);
        if first {
            let mut max_dist = self.sidelen;
            loop {
                let swaps = self.generation(&mut pixels, max_dist);
                if (max_dist < 4 && swaps < 10) || cancel.load(Ordering::Relaxed) {
                    break;
                }
                max_dist = (max_dist as f32 * 0.97).max(2.0) as u32;
            }
        } else {
            let mut max_dist = (self.sidelen / 8).max(4) as f32;
            for _ in 0..FOLLOW_UP_GENERATIONS {
                self.generation(&mut pixels, max_dist as u32);
                max_dist = (max_dist * 0.85).max(2.0);
            }
        }
        let s = self.sidelen as usize;
        self.assignments = pixels
            .iter()
            .map(|p| p.src_y as usize * s + p.src_x as usize)
            .collect();
        make_new_img(source, &self.assignments, self.sidelen)
    }
}

fn run(
    spec: VideoJobSpec,
    fps: f32,
    status: &Mutex<VideoStatus>,
    cancel: &AtomicBool,
) -> Result<Option<VideoResult>, String> {
    let settings = &spec.settings;
    let side = settings.sidelen;
    let mut solver = FrameSolver::new(settings)?;

    let (fw, fh) = spec.frame_size;
    let mut reader = VideoReader::open(&spec.input, fw, fh, fps, Some(spec.max_seconds))?;

    let scale = (OUTPUT_SIZE / side).max(1);
    let temp_out = media::temp_video_path();
    let mut writer = Mp4Writer::create(
        &temp_out,
        side,
        side,
        fps,
        PixelFormat::Rgb24,
        Some((side * scale, side * scale)),
        Some((&spec.input, Some(spec.max_seconds))),
    )?;

    let mut frames: Vec<Vec<u8>> = vec![];
    let mut frame_idx = 0u32;
    while let Some(frame) = reader.next_frame() {
        if cancel.load(Ordering::Relaxed) {
            writer.cancel();
            return Ok(None);
        }
        let cropped = settings.source_crop_scale.apply(&frame, side);
        let source: Vec<(u8, u8, u8)> = cropped.pixels().map(|p| (p[0], p[1], p[2])).collect();
        let out = solver.solve(&cropped, &source, frame_idx == 0, cancel);
        writer.write_frame(&out)?;
        frame_idx += 1;

        if let VideoStatus::Running {
            frame,
            total_frames: tf,
            preview,
            preview_version,
        } = &mut *status.lock().unwrap()
        {
            *frame = frame_idx;
            *tf = (*tf).max(frame_idx);
            *preview = Some((side, out.clone()));
            *preview_version += 1;
        }
        frames.push(out);
    }
    drop(reader);

    if frame_idx == 0 {
        writer.cancel();
        return Err("couldn't read any frames from this video".into());
    }
    writer.finish()?;
    let audio = media::decode_audio(&temp_out, AUDIO_RATE);
    Ok(Some(VideoResult {
        mp4: temp_out,
        side,
        fps,
        frames,
        audio,
        name: spec.name,
    }))
}
