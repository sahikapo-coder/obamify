//! Media helpers for the desktop app: loading any image format (including HEIC),
//! reading video frames and writing MP4 files. Video work is done through ffmpeg,
//! which is bundled inside the macOS app (or found on the system).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};

use image::{DynamicImage, ImageDecoder, ImageReader, RgbImage};

pub const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jfif", "webp", "gif", "bmp", "tif", "tiff", "tga", "ico", "qoi", "pnm",
    "pbm", "pgm", "ppm", "hdr", "exr", "dds", "heic", "heif", "hif", "avif", "jxl", "psd", "jp2",
    "dng", "cr2", "nef", "arw",
];

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mov", "m4v", "mkv", "webm", "avi", "wmv", "flv", "mpg", "mpeg", "3gp", "mts", "m2ts",
    "ts", "ogv", "hevc",
];

pub fn is_video_path(path: &Path) -> bool {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .is_some_and(|e| VIDEO_EXTENSIONS.contains(&e.as_str()))
}

fn temp_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("obamify-{}-{}", uuid::Uuid::new_v4(), name))
}

/// Locate an ffmpeg executable: bundled next to the app first, then common install locations.
pub fn find_ffmpeg() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    let mut candidates: Vec<PathBuf> = vec![];
    if let Ok(p) = std::env::var("OBAMIFY_FFMPEG") {
        candidates.push(PathBuf::from(p));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(exe_name));
            candidates.push(dir.join("../Resources").join(exe_name));
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            candidates.push(dir.join(exe_name));
        }
    }
    for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        candidates.push(Path::new(dir).join(exe_name));
    }
    candidates.into_iter().find(|p| p.is_file())
}

pub fn ffmpeg_or_err() -> Result<PathBuf, String> {
    find_ffmpeg().ok_or_else(|| {
        "ffmpeg wasn't found, so videos can't be processed. \
         Install it with `brew install ffmpeg` (or use the obamify build that bundles it)."
            .to_string()
    })
}

fn ffmpeg_cmd(ffmpeg: &Path) -> Command {
    let mut c = Command::new(ffmpeg);
    c.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    c
}

fn decode_with_image_crate(path: &Path) -> Result<DynamicImage, String> {
    let reader = ImageReader::open(path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    Ok(img)
}

/// Load an image of (almost) any type. Common formats are decoded directly; anything else
/// (HEIC, AVIF, RAW, ...) is converted with macOS's built-in `sips` or with ffmpeg.
pub fn load_image_any(path: &Path) -> Result<RgbImage, String> {
    let first_err = match decode_with_image_crate(path) {
        Ok(img) => return Ok(img.to_rgb8()),
        Err(e) => e,
    };

    let tmp = temp_path("convert.png");
    let cleanup = |r: Result<RgbImage, String>| {
        std::fs::remove_file(&tmp).ok();
        r
    };

    // macOS: sips understands HEIC/HEIF/AVIF/RAW and applies the photo's rotation
    if cfg!(target_os = "macos") {
        let ok = Command::new("/usr/bin/sips")
            .args(["-s", "format", "png"])
            .arg(path)
            .arg("--out")
            .arg(&tmp)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            if let Ok(img) = decode_with_image_crate(&tmp) {
                return cleanup(Ok(img.to_rgb8()));
            }
        }
    }

    if let Some(ffmpeg) = find_ffmpeg() {
        let ok = ffmpeg_cmd(&ffmpeg)
            .arg("-y")
            .arg("-i")
            .arg(path)
            .args(["-frames:v", "1", "-update", "1"])
            .arg(&tmp)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            if let Ok(img) = decode_with_image_crate(&tmp) {
                return cleanup(Ok(img.to_rgb8()));
            }
        }
    }

    cleanup(Err(format!("couldn't read this image ({first_err})")))
}

/// Information about a video, worked out from its (auto-rotated) first frame.
pub struct VideoInfo {
    pub first_frame: RgbImage,
    pub fps: f32,
    pub duration: Option<f32>,
}

fn parse_hms(s: &str) -> Option<f32> {
    let mut parts = s.trim().split(':');
    let h: f32 = parts.next()?.parse().ok()?;
    let m: f32 = parts.next()?.parse().ok()?;
    let sec: f32 = parts.next()?.parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + sec)
}

pub fn probe_video(path: &Path) -> Result<VideoInfo, String> {
    let ffmpeg = ffmpeg_or_err()?;

    // `ffmpeg -i file` prints stream info (fps, duration) to stderr
    let out = Command::new(&ffmpeg)
        .args(["-hide_banner", "-nostdin", "-i"])
        .arg(path)
        .output()
        .map_err(|e| format!("couldn't run ffmpeg: {e}"))?;
    let info = String::from_utf8_lossy(&out.stderr);

    let duration = info
        .lines()
        .find_map(|l| l.trim().strip_prefix("Duration: "))
        .and_then(|rest| parse_hms(rest.split(',').next()?));

    let fps = info
        .lines()
        .filter(|l| l.contains("Video:"))
        .find_map(|l| {
            l.split(',').find_map(|part| {
                let part = part.trim();
                part.strip_suffix(" fps")
                    .or_else(|| part.strip_suffix(" tbr"))
                    .and_then(|n| n.trim().parse::<f32>().ok())
            })
        })
        .filter(|f| *f > 0.0 && f.is_finite())
        .unwrap_or(30.0);

    let tmp = temp_path("frame.png");
    let ok = ffmpeg_cmd(&ffmpeg)
        .arg("-y")
        .arg("-i")
        .arg(path)
        .args(["-frames:v", "1", "-update", "1"])
        .arg(&tmp)
        .status()
        .is_ok_and(|s| s.success());
    let frame = if ok {
        decode_with_image_crate(&tmp).map(|i| i.to_rgb8())
    } else {
        Err("this doesn't look like a video ffmpeg can read".to_string())
    };
    std::fs::remove_file(&tmp).ok();

    Ok(VideoInfo {
        first_frame: frame?,
        fps,
        duration,
    })
}

/// Streams decoded RGB frames from a video file.
pub struct VideoReader {
    child: Child,
    pub width: u32,
    pub height: u32,
}

impl VideoReader {
    pub fn open(
        path: &Path,
        width: u32,
        height: u32,
        fps: f32,
        max_seconds: Option<f32>,
    ) -> Result<Self, String> {
        let ffmpeg = ffmpeg_or_err()?;
        let mut cmd = ffmpeg_cmd(&ffmpeg);
        if let Some(t) = max_seconds {
            cmd.args(["-t", &format!("{t:.3}")]);
        }
        cmd.arg("-i")
            .arg(path)
            .args([
                "-an",
                "-vf",
                &format!("fps={fps:.4},scale={width}:{height}:flags=area"),
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "-",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let child = cmd
            .spawn()
            .map_err(|e| format!("couldn't start ffmpeg: {e}"))?;
        Ok(Self {
            child,
            width,
            height,
        })
    }

    pub fn next_frame(&mut self) -> Option<RgbImage> {
        let mut buf = vec![0u8; (self.width * self.height * 3) as usize];
        let stdout = self.child.stdout.as_mut()?;
        stdout.read_exact(&mut buf).ok()?;
        RgbImage::from_raw(self.width, self.height, buf)
    }
}

impl Drop for VideoReader {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// Pick the best H.264 encoder this ffmpeg has (libx264, then Apple's hardware encoder).
fn video_encoder_args(ffmpeg: &Path) -> &'static [&'static str] {
    static ARGS: std::sync::OnceLock<&'static [&'static str]> = std::sync::OnceLock::new();
    ARGS.get_or_init(|| {
        let encoders = Command::new(ffmpeg)
            .args(["-hide_banner", "-encoders"])
            .stderr(Stdio::null())
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        if encoders.contains("libx264") {
            &["-c:v", "libx264", "-preset", "medium", "-crf", "17"]
        } else if encoders.contains("h264_videotoolbox") {
            &["-c:v", "h264_videotoolbox", "-b:v", "12M"]
        } else {
            &["-c:v", "mpeg4", "-q:v", "2"]
        }
    })
}

/// Writes raw frames to an H.264 MP4 file through ffmpeg.
pub struct Mp4Writer {
    child: Child,
    stdin: Option<ChildStdin>,
    stderr_thread: Option<std::thread::JoinHandle<String>>,
    frame_bytes: usize,
    pub path: PathBuf,
}

pub enum PixelFormat {
    Rgb24,
    Rgba,
}

impl Mp4Writer {
    /// `scale_to` upscales each frame (nearest neighbour, keeps the pixel look).
    /// `audio_from` copies the audio track from another file (e.g. the original video).
    pub fn create(
        path: &Path,
        width: u32,
        height: u32,
        fps: f32,
        format: PixelFormat,
        scale_to: Option<(u32, u32)>,
        audio_from: Option<(&Path, Option<f32>)>,
    ) -> Result<Self, String> {
        let ffmpeg = ffmpeg_or_err()?;
        let (pix_fmt, bpp) = match format {
            PixelFormat::Rgb24 => ("rgb24", 3),
            PixelFormat::Rgba => ("rgba", 4),
        };
        let (out_w, out_h) = scale_to.unwrap_or((width, height));
        // H.264 with yuv420p needs even dimensions
        let (out_w, out_h) = (out_w + out_w % 2, out_h + out_h % 2);

        let mut cmd = ffmpeg_cmd(&ffmpeg);
        cmd.arg("-y").args([
            "-f",
            "rawvideo",
            "-pix_fmt",
            pix_fmt,
            "-s",
            &format!("{width}x{height}"),
            "-r",
            &format!("{fps:.4}"),
            "-i",
            "-",
        ]);
        if let Some((audio, max_seconds)) = audio_from {
            if let Some(t) = max_seconds {
                cmd.args(["-t", &format!("{t:.3}")]);
            }
            cmd.arg("-i").arg(audio);
            cmd.args([
                "-map",
                "0:v:0",
                "-map",
                "1:a:0?",
                "-c:a",
                "aac",
                "-b:a",
                "192k",
                "-shortest",
            ]);
        }
        cmd.args(["-vf", &format!("scale={out_w}:{out_h}:flags=neighbor")])
            .args(video_encoder_args(&ffmpeg))
            .args(["-pix_fmt", "yuv420p", "-movflags", "+faststart"])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("couldn't start ffmpeg: {e}"))?;
        let stdin = child.stdin.take();
        let mut stderr = child.stderr.take();
        let stderr_thread = std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(e) = stderr.as_mut() {
                e.read_to_string(&mut s).ok();
            }
            s
        });
        Ok(Self {
            child,
            stdin,
            stderr_thread: Some(stderr_thread),
            frame_bytes: (width * height * bpp) as usize,
            path: path.to_path_buf(),
        })
    }

    pub fn write_frame(&mut self, data: &[u8]) -> Result<(), String> {
        if data.len() != self.frame_bytes {
            return Err(format!(
                "frame size mismatch ({} != {})",
                data.len(),
                self.frame_bytes
            ));
        }
        match self.stdin.as_mut() {
            Some(stdin) => stdin.write_all(data).map_err(|_| self.fail_message()),
            None => Err("video writer already closed".into()),
        }
    }

    fn fail_message(&mut self) -> String {
        self.stdin = None;
        self.child.wait().ok();
        let log = self
            .stderr_thread
            .take()
            .and_then(|t| t.join().ok())
            .unwrap_or_default();
        format!("ffmpeg failed: {}", log.trim())
    }

    pub fn finish(mut self) -> Result<PathBuf, String> {
        self.stdin = None; // closes the pipe so ffmpeg finalises the file
        let status = self.child.wait().map_err(|e| e.to_string())?;
        let log = self
            .stderr_thread
            .take()
            .and_then(|t| t.join().ok())
            .unwrap_or_default();
        if status.success() {
            Ok(self.path.clone())
        } else {
            Err(format!("ffmpeg failed: {}", log.trim()))
        }
    }

    pub fn cancel(mut self) {
        self.stdin = None;
        self.child.kill().ok();
        self.child.wait().ok();
        std::fs::remove_file(&self.path).ok();
    }
}

/// Move a finished temp file to where the user wants it (works across disks).
pub fn move_file(from: &Path, to: &Path) -> Result<(), String> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to).map_err(|e| e.to_string())?;
    std::fs::remove_file(from).ok();
    Ok(())
}

pub fn temp_video_path() -> PathBuf {
    temp_path("video.mp4")
}

/// Decode a file's audio track to interleaved stereo f32 samples (None if it has no audio).
pub fn decode_audio(path: &Path, rate: u32) -> Option<Vec<f32>> {
    let ffmpeg = find_ffmpeg()?;
    let out = ffmpeg_cmd(&ffmpeg)
        .arg("-i")
        .arg(path)
        .args([
            "-vn",
            "-ac",
            "2",
            "-ar",
            &rate.to_string(),
            "-f",
            "f32le",
            "-",
        ])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.len() < 8 {
        return None;
    }
    Some(
        out.stdout
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect(),
    )
}
