use crate::app::calculate::ProgressMsg;

use image::imageops;
use serde::Deserialize;
use serde::Serialize;
use uuid::Uuid;

use std::error::Error;

// pub(crate) fn save_result(
//     target: image::SourceImg,
//     base_name: String,
//     source: image::SourceImg,
//     assignments: Vec<usize>,
//     img: image::SourceImg,
// ) -> Result<String, Box<dyn Error>> {
//     let mut dir_name = base_name.clone();
//     let mut counter = 1;
//     while std::path::Path::new(&format!("./presets/{}", dir_name)).exists() {
//         dir_name = format!("{}_{}", base_name, counter);
//         counter += 1;
//     }
//     std::fs::create_dir_all(format!("./presets/{}", dir_name))?;
//     img.save(format!("./presets/{}/output.png", dir_name))?;
//     source.save(format!("./presets/{}/source.png", dir_name))?;
//     target.save(format!("./presets/{}/target.png", dir_name))?;
//     std::fs::write(
//         format!("./presets/{}/assignments.json", dir_name),
//         serialize_assignments(assignments),
//     )?;
//     Ok(dir_name)
// }

pub trait ProgressSink {
    fn send(&mut self, msg: ProgressMsg);
}
// Native-friendly adapter
impl ProgressSink for std::sync::mpsc::SyncSender<ProgressMsg> {
    fn send(&mut self, msg: ProgressMsg) {
        let _ = std::sync::mpsc::SyncSender::send(self, msg);
    }
}

// Allow using closures as progress sinks in WASM
impl<T> ProgressSink for T
where
    T: FnMut(crate::app::calculate::ProgressMsg),
{
    fn send(&mut self, msg: crate::app::calculate::ProgressMsg) {
        self(msg);
    }
}

#[allow(clippy::type_complexity)]
pub(crate) fn get_images(
    source: SourceImg,
    settings: &GenerationSettings,
) -> Result<(Vec<(u8, u8, u8)>, Vec<(u8, u8, u8)>, Vec<i64>), Box<dyn Error>> {
    let source = settings.source_crop_scale.apply(&source, settings.sidelen);
    let source_pixels = source
        .pixels()
        .map(|p| (p[0], p[1], p[2]))
        .collect::<Vec<_>>();

    let (target, weights) = settings.get_target_for_source(&source)?;
    let target_pixels = target
        .pixels()
        .map(|p| (p[0], p[1], p[2]))
        .collect::<Vec<_>>();
    assert_eq!(source_pixels.len(), target_pixels.len());
    Ok((source_pixels, target_pixels, weights))
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct CropScale {
    pub x: f32,     // -1: all left, 0: center, 1: all right
    pub y: f32,     // -1: all top, 0: center, 1: all bottom
    pub scale: f32, // 1: fit within frame, >1: zoom in, <1: not allowed
}

impl CropScale {
    pub fn identity() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            scale: 1.0,
        }
    }

    pub fn apply(&self, img: &SourceImg, sidelen: u32) -> SourceImg {
        let (w, h) = img.dimensions();

        let s = self.scale.max(1.0);

        let base_side = w.min(h) as f32;
        let mut crop_side = (base_side / s).floor().max(1.0);

        crop_side = crop_side.min(w as f32).min(h as f32);

        let max_x_off = (w as f32 - crop_side).max(0.0);
        let max_y_off = (h as f32 - crop_side).max(0.0);

        let xn = (self.x.clamp(-1.0, 1.0) + 1.0) * 0.5;
        let yn = (self.y.clamp(-1.0, 1.0) + 1.0) * 0.5;

        let x0 = (xn * max_x_off).floor() as u32;
        let y0 = (yn * max_y_off).floor() as u32;
        let cs = crop_side as u32;
        let cropped = imageops::crop_imm(img, x0, y0, cs, cs).to_image();

        if cs == sidelen {
            cropped
        } else {
            imageops::resize(&cropped, sidelen, sidelen, imageops::FilterType::Lanczos3)
        }
    }
}

/// Where the target (Obama) goes when only part of the source should be transformed.
/// All values are fractions of the (cropped, square) source image.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct Placement {
    pub cx: f32,
    pub cy: f32,
    pub size: f32,
}

impl Placement {
    pub fn centered() -> Self {
        Self {
            cx: 0.5,
            cy: 0.45,
            size: 0.5,
        }
    }

    pub fn clamp(&mut self) {
        self.size = self.size.clamp(0.08, 1.5);
        self.cx = self.cx.clamp(0.0, 1.0);
        self.cy = self.cy.clamp(0.0, 1.0);
    }
}

/// Colour-match weight for pixels outside the placed target (they should mostly stay put).
const OUTSIDE_PLACEMENT_WEIGHT: f32 = 128.0;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Algorithm {
    Optimal,
    Genetic,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct GenerationSettings {
    pub id: Uuid,
    pub name: String,

    pub proximity_importance: i64,
    pub algorithm: Algorithm,

    pub sidelen: u32,
    custom_target: Option<(u32, u32, Vec<u8>)>,
    pub target_crop_scale: CropScale,
    pub source_crop_scale: CropScale,
    /// When set, only this part of the source is turned into the target.
    #[serde(default)]
    pub placement: Option<Placement>,
}

pub type SourceImg = image::RgbImage;

impl GenerationSettings {
    pub fn default(id: Uuid, name: String) -> Self {
        Self {
            name,
            proximity_importance: 13, // 20
            algorithm: Algorithm::Genetic,
            id,
            sidelen: 128,
            custom_target: None,
            target_crop_scale: CropScale::identity(),
            source_crop_scale: CropScale::identity(),
            placement: None,
        }
    }

    pub fn get_target(&self) -> Result<(SourceImg, Vec<i64>), Box<dyn std::error::Error>> {
        self.get_target_sized(self.sidelen)
    }

    fn get_target_sized(
        &self,
        side: u32,
    ) -> Result<(SourceImg, Vec<i64>), Box<dyn std::error::Error>> {
        let target = self.get_raw_target();
        let target = self.target_crop_scale.apply(&target, side);
        let weights = if self.custom_target.is_some() {
            vec![255; (side * side) as usize] // uniform weights
        } else {
            load_weights(self.target_mask(side))
        };
        Ok((target, weights))
    }

    /// Which parts of the target matter (white = the face). Custom targets use a soft oval.
    pub(crate) fn target_mask(&self, side: u32) -> SourceImg {
        if self.custom_target.is_some() {
            let mut mask = SourceImg::new(side, side);
            let c = side as f32 / 2.0;
            for (x, y, p) in mask.enumerate_pixels_mut() {
                let dx = (x as f32 + 0.5 - c) / c;
                let dy = (y as f32 + 0.5 - c) / c;
                let r = (dx * dx + dy * dy).sqrt();
                let v = ((1.0 - r) / 0.2).clamp(0.0, 1.0);
                let v = (v * 255.0) as u8;
                *p = image::Rgb([v, v, v]);
            }
            mask
        } else {
            let weights = image::load_from_memory(include_bytes!("weights256.png"))
                .unwrap()
                .to_rgb8();
            self.target_crop_scale.apply(&weights, side)
        }
    }

    /// The target to aim for when transforming `source` (already cropped to a square).
    /// Without a placement this is just the target image. With one, it is the source itself
    /// with the target blended in at the chosen spot, so only that part changes.
    pub fn get_target_for_source(
        &self,
        source: &SourceImg,
    ) -> Result<(SourceImg, Vec<i64>), Box<dyn std::error::Error>> {
        let side = source.width();
        let Some(placement) = self.placement else {
            return self.get_target_sized(side);
        };

        let box_side = ((placement.size * side as f32).round() as u32).clamp(4, side * 2);
        let target = self
            .target_crop_scale
            .apply(&self.get_raw_target(), box_side);
        let mask = self.target_mask(box_side);

        let x0 = (placement.cx * side as f32 - box_side as f32 / 2.0).round() as i64;
        let y0 = (placement.cy * side as f32 - box_side as f32 / 2.0).round() as i64;

        let mut out = source.clone();
        let mut weights = vec![OUTSIDE_PLACEMENT_WEIGHT as i64; (side * side) as usize];
        for by in 0..box_side {
            for bx in 0..box_side {
                let (x, y) = (x0 + bx as i64, y0 + by as i64);
                if x < 0 || y < 0 || x >= side as i64 || y >= side as i64 {
                    continue;
                }
                let (x, y) = (x as u32, y as u32);
                let m = mask.get_pixel(bx, by)[0] as f32 / 255.0;
                if m <= 0.0 {
                    continue;
                }
                let s = *source.get_pixel(x, y);
                let t = target.get_pixel(bx, by);
                let mix = |a: u8, b: u8| (a as f32 * (1.0 - m) + b as f32 * m).round() as u8;
                out.put_pixel(
                    x,
                    y,
                    image::Rgb([mix(s[0], t[0]), mix(s[1], t[1]), mix(s[2], t[2])]),
                );
                weights[(y * side + x) as usize] =
                    (OUTSIDE_PLACEMENT_WEIGHT + (255.0 - OUTSIDE_PLACEMENT_WEIGHT) * m) as i64;
            }
        }
        Ok((out, weights))
    }

    pub(crate) fn get_raw_target(&self) -> SourceImg {
        if let Some((w, h, data)) = &self.custom_target {
            image::ImageBuffer::from_vec(*w, *h, data.clone()).unwrap()
        } else {
            image::load_from_memory(include_bytes!("target256.png"))
                .unwrap()
                .to_rgb8()
        }
    }

    pub(crate) fn set_raw_target(&mut self, img: SourceImg) {
        let (w, h) = img.dimensions();
        let data = img.into_raw();
        self.custom_target = Some((w, h, data));
    }

    pub fn clone_with_new_id(&self) -> Self {
        let mut new = self.clone();
        new.id = Uuid::new_v4();

        new.name = if let Some(v_pos) = self.name.rfind(" v") {
            let potential_version = &self.name[v_pos + 2..];
            if let Ok(version) = potential_version.parse::<u32>() {
                let base_name = &self.name[..v_pos];
                format!("{} v{}", base_name, version + 1)
            } else {
                format!("{} v2", self.name)
            }
        } else {
            format!("{} v2", self.name)
        };

        new
    }
}

pub fn load_weights(source: SourceImg) -> Vec<i64> {
    let (width, height) = source.dimensions();
    let mut weights = vec![0; (width * height) as usize];
    for (x, y, pixel) in source.enumerate_pixels() {
        let weight = pixel[0] as i64;
        weights[(y * width + x) as usize] = weight;
    }
    weights
}
