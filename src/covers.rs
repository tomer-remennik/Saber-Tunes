//! Cover art, decoded in the background and kept as small textures.

use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureOptions};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar, Mutex};

const SIZE: u32 = 112;
const KEEP: usize = 300;

struct Entry {
    /// `None` while loading or when there is no usable image.
    art: Option<Art>,
    used: u64,
}
#[derive(Clone)]
pub struct Art {
    pub texture: TextureHandle,
    pub tint: Color32,
}

type Jobs = Arc<(Mutex<Vec<PathBuf>>, Condvar)>;

pub struct Covers {
    cache: HashMap<PathBuf, Entry>,
    jobs: Jobs,
    done: Receiver<(PathBuf, Option<(ColorImage, Color32)>)>,
    frame: u64,
}

impl Covers {
    pub fn new(ctx: &egui::Context) -> Self {
        let jobs: Jobs = Default::default();
        let (tx, done) = channel();
        for _ in 0..2 {
            let (jobs, tx, ctx) = (jobs.clone(), tx.clone(), ctx.clone());
            std::thread::spawn(move || loop {
                let path = {
                    let mut list = jobs.0.lock().unwrap();
                    loop {
                        // Newest first: that's what is on screen right now.
                        if let Some(p) = list.pop() {
                            break p;
                        }
                        list = jobs.1.wait(list).unwrap();
                    }
                };
                let image = decode(&path);
                if tx.send((path, image)).is_err() {
                    return;
                }
                ctx.request_repaint();
            });
        }
        Self { cache: HashMap::new(), jobs, done, frame: 0 }
    }

    /// Call once per frame, before drawing.
    pub fn begin_frame(&mut self, ctx: &egui::Context) {
        self.frame += 1;
        while let Ok((path, image)) = self.done.try_recv() {
            let art = image.map(|(img, tint)| Art { texture: ctx.load_texture("cover", img, TextureOptions::LINEAR), tint });
            self.cache.insert(path, Entry { art, used: self.frame });
        }
        if self.cache.len() > KEEP {
            let mut ages: Vec<u64> = self.cache.values().map(|e| e.used).collect();
            ages.sort_unstable();
            let cut = ages[ages.len() - KEEP * 3 / 4];
            self.cache.retain(|_, e| e.used >= cut);
        }
        // Forget requests for rows that were scrolled past.
        let mut list = self.jobs.0.lock().unwrap();
        if list.len() > 40 {
            let extra = list.len() - 40;
            for p in list.drain(..extra) {
                self.cache.remove(&p);
            }
        }
    }

    pub fn get(&mut self, path: &Path) -> Option<Art> {
        if let Some(e) = self.cache.get_mut(path) {
            e.used = self.frame;
            return e.art.clone();
        }
        self.cache.insert(path.to_path_buf(), Entry { art: None, used: self.frame });
        self.jobs.0.lock().unwrap().push(path.to_path_buf());
        self.jobs.1.notify_one();
        None
    }
}

fn decode(path: &Path) -> Option<(ColorImage, Color32)> {
    // Go by content: plenty of maps have JPEGs named .png and the like.
    let mut reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(12_000);
    limits.max_image_height = Some(12_000);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let side = img.width().min(img.height());
    let square = img.crop_imm((img.width() - side) / 2, (img.height() - side) / 2, side, side);
    let small = if side > SIZE * 2 { square.thumbnail_exact(SIZE * 2, SIZE * 2) } else { square };
    let small = small.resize_exact(SIZE, SIZE, image::imageops::FilterType::Triangle).to_rgba8();

    // Average colour, weighted towards the saturated pixels.
    let (mut sum, mut total) = ([0.0f32; 3], 0.0f32);
    for p in small.pixels() {
        let [r, g, b, _] = p.0.map(|v| v as f32);
        let w = r.max(g).max(b) - r.min(g).min(b) + 4.0;
        for (s, v) in sum.iter_mut().zip([r, g, b]) {
            *s += v * w;
        }
        total += w;
    }
    let tint = sum.map(|s| (s / total) as u8);
    let image = ColorImage::from_rgba_unmultiplied([SIZE as usize; 2], small.as_raw());
    Some((image, Color32::from_rgb(tint[0], tint[1], tint[2])))
}
