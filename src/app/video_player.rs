//! In-app player for obamified videos: plays the frames (with sound) and lets the user
//! save the MP4 if they want to keep it.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use egui::TextureHandle;

use crate::app::calculate::video::{AUDIO_RATE, VideoResult};

pub struct VideoPlayer {
    video: Arc<VideoResult>,
    texture: Option<(usize, TextureHandle)>,
    playing: bool,
    /// Playback position (seconds) at `anchor`.
    pos: f32,
    anchor: Option<Instant>,
    muted: bool,
    audio_out: Option<(rodio::OutputStream, rodio::OutputStreamHandle)>,
    audio_failed: bool,
    sink: Option<rodio::Sink>,
    saved_to: Option<PathBuf>,
    error: Option<String>,
}

impl VideoPlayer {
    pub fn new(video: Arc<VideoResult>) -> Self {
        let mut player = Self {
            video,
            texture: None,
            playing: false,
            pos: 0.0,
            anchor: None,
            muted: false,
            audio_out: None,
            audio_failed: false,
            sink: None,
            saved_to: None,
            error: None,
        };
        player.play();
        player
    }

    fn duration(&self) -> f32 {
        self.video.frames.len() as f32 / self.video.fps
    }

    fn current_pos(&self) -> f32 {
        match self.anchor {
            Some(t) if self.playing => self.pos + t.elapsed().as_secs_f32(),
            _ => self.pos,
        }
    }

    fn start_audio(&mut self) {
        self.sink = None;
        if self.muted || !self.playing || self.audio_failed {
            return;
        }
        let Some(samples) = &self.video.audio else {
            return;
        };
        if self.audio_out.is_none() {
            match rodio::OutputStream::try_default() {
                Ok(out) => self.audio_out = Some(out),
                Err(_) => {
                    self.audio_failed = true;
                    return;
                }
            }
        }
        let Some((_, handle)) = &self.audio_out else {
            return;
        };
        let start = ((self.pos * AUDIO_RATE as f32) as usize * 2).min(samples.len());
        if start >= samples.len() {
            return;
        }
        if let Ok(sink) = rodio::Sink::try_new(handle) {
            sink.append(rodio::buffer::SamplesBuffer::new(
                2,
                AUDIO_RATE,
                samples[start..].to_vec(),
            ));
            sink.play();
            self.sink = Some(sink);
        }
    }

    fn play(&mut self) {
        if self.pos >= self.duration() {
            self.pos = 0.0;
        }
        self.playing = true;
        self.anchor = Some(Instant::now());
        self.start_audio();
    }

    fn pause(&mut self) {
        self.pos = self.current_pos().min(self.duration());
        self.playing = false;
        self.anchor = None;
        self.sink = None;
    }

    fn seek(&mut self, to: f32) {
        self.pos = to.clamp(0.0, self.duration());
        if self.playing {
            self.anchor = Some(Instant::now());
            self.start_audio();
        }
    }

    fn save(&mut self) {
        let safe_name: String = self
            .video
            .name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if let Some(path) = rfd::FileDialog::new()
            .set_title("save obamified video")
            .add_filter("mp4 video", &["mp4"])
            .set_file_name(format!("obamify_{safe_name}.mp4"))
            .save_file()
        {
            match std::fs::copy(&self.video.mp4, &path) {
                Ok(_) => {
                    self.saved_to = Some(path);
                    self.error = None;
                }
                Err(e) => self.error = Some(format!("couldn't save: {e}")),
            }
        }
    }

    /// Draws the player window. Returns false when the user closes it.
    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        // loop back to the start
        if self.playing && self.current_pos() >= self.duration() {
            self.pos = 0.0;
            self.anchor = Some(Instant::now());
            self.start_audio();
        }

        let n = self.video.frames.len();
        let frame_idx = ((self.current_pos() * self.video.fps) as usize).min(n.saturating_sub(1));
        let side = self.video.side as usize;
        if self.texture.as_ref().is_none_or(|(i, _)| *i != frame_idx) {
            let image = egui::ColorImage::from_rgb([side, side], &self.video.frames[frame_idx]);
            match &mut self.texture {
                Some((i, tex)) => {
                    tex.set(image, egui::TextureOptions::NEAREST);
                    *i = frame_idx;
                }
                None => {
                    let tex =
                        ctx.load_texture("video_player", image, egui::TextureOptions::NEAREST);
                    self.texture = Some((frame_idx, tex));
                }
            }
        }

        let mut open = true;
        let screen = ctx.available_rect();
        let view = (screen.width().min(screen.height()) * 0.6).clamp(200.0, 520.0);

        egui::Window::new("obamified video")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                if let Some((_, tex)) = &self.texture {
                    ui.add(
                        egui::Image::from_texture(tex).fit_to_exact_size(egui::vec2(view, view)),
                    );
                }

                let duration = self.duration();
                let mut pos = self.current_pos().min(duration);
                ui.spacing_mut().slider_width = view - 16.0;
                let response = ui.add(
                    egui::Slider::new(&mut pos, 0.0..=duration)
                        .show_value(false)
                        .trailing_fill(true),
                );
                // only seek when the user actually moves the slider
                if response.changed() && (response.dragged() || response.clicked()) {
                    self.seek(pos);
                }

                ui.horizontal(|ui| {
                    if self.playing {
                        if ui.button("⏸ pause").clicked() {
                            self.pause();
                        }
                    } else if ui.button("▶ play").clicked() {
                        self.play();
                    }
                    if self.video.audio.is_some()
                        && ui
                            .button(if self.muted {
                                "🔇 unmute"
                            } else {
                                "🔊 mute"
                            })
                            .clicked()
                    {
                        self.muted = !self.muted;
                        self.start_audio();
                    }
                    ui.label(format!("{:.1}s / {:.1}s", pos, duration));
                });

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("💾 save video").clicked() {
                        self.save();
                    }
                    if let Some(path) = &self.saved_to {
                        if ui.button("show in folder").clicked() {
                            opener::reveal(path).ok();
                        }
                    }
                    if ui.button("close").clicked() {
                        open = false;
                    }
                });
                if self.saved_to.is_some() {
                    ui.label(egui::RichText::new("saved!").weak());
                }
                if let Some(err) = &self.error {
                    ui.colored_label(egui::Color32::LIGHT_RED, err);
                }
            });
        open
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        // the temp copy is no longer needed; anything saved was copied elsewhere
        std::fs::remove_file(&self.video.mp4).ok();
    }
}
