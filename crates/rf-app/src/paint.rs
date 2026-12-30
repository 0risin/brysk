//! What a surface looks like: its colour and, if there is one, its picture (kept small).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Longer sides are scaled down to this.
const SIDE: u32 = 512;
/// Past this many a mesh's further surfaces are plain.
const MOST: usize = 400;

pub struct Texture {
    w: usize,
    h: usize,
    rgba: Vec<[u8; 4]>,
}

impl Texture {
    /// The texel at (u, v), v upwards, repeating; channels from 0 to 1.
    pub fn at(&self, u: f32, v: f32) -> [f32; 4] {
        let x = ((u - u.floor()) * self.w as f32) as usize;
        let y = ((1. - (v - v.floor())) * self.h as f32) as usize;
        self.rgba[y.min(self.h - 1) * self.w + x.min(self.w - 1)].map(|c| f32::from(c) / 255.)
    }

    fn from(picture: image::DynamicImage) -> Option<Self> {
        let picture = if picture.width().max(picture.height()) > SIDE { picture.thumbnail(SIDE, SIDE) } else { picture };
        let picture = picture.into_rgba8();
        let (w, h) = (picture.width() as usize, picture.height() as usize);
        (w > 0 && h > 0).then(|| Self { w, h, rgba: picture.pixels().map(|p| p.0).collect() })
    }

    pub fn read(data: &[u8], path: Option<&Path>) -> Option<Self> {
        // (targa files have no signature: told by their name)
        let format = image::guess_format(data).ok().or_else(|| path.and_then(|p| image::ImageFormat::from_path(p).ok()))?;
        Self::from(image::load_from_memory_with_format(data, format).ok()?)
    }

    fn open(path: &Path) -> Option<Self> {
        if std::fs::metadata(path).ok()?.len() > 200 * 1024 * 1024 {
            return None;
        }
        if crate::file_viewer::cloud_only(path) {
            return None;
        }
        let data = std::fs::read(path).ok()?;
        if let Some(t) = Self::read(&data, Some(path)) {
            return Some(t);
        }
        // Photoshop files and the like: macOS reads them
        if cfg!(target_os = "macos") && data.starts_with(b"8BPS") {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let at = std::env::temp_dir().join(format!("brysk-texture-{}-{}.png", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
            let done = std::process::Command::new("/usr/bin/sips").args(["-Z", "512", "-s", "format", "png"]).arg(path).arg("--out").arg(&at).output().is_ok_and(|o| o.status.success());
            let out = done.then(|| std::fs::read(&at).ok()).flatten().and_then(|d| Self::read(&d, None));
            let _ = std::fs::remove_file(at);
            return out;
        }
        None
    }
}

/// One value out of a picture: which channel.
pub type Map = Option<(Arc<Texture>, usize)>;

/// A surface as physically based shading wants it. Where there is a map it gives the value, and
/// the matching number scales it.
#[derive(Clone)]
pub struct Paint {
    pub color: [f32; 3],
    pub texture: Option<Arc<Texture>>,
    /// Tangent space, green up.
    pub normal: Option<Arc<Texture>>,
    pub normal_scale: f32,
    pub metal: Map,
    pub metallic: f32,
    pub rough: Map,
    pub roughness: f32,
    /// The map holds smoothness: roughness is what is left of it (times `smoothness`).
    pub smooth_map: bool,
    pub smoothness: f32,
    pub occlusion: Map,
    pub glow: Option<Arc<Texture>>,
    pub glow_color: [f32; 3],
    pub scale: [f32; 2],
    pub offset: [f32; 2],
}

impl Default for Paint {
    fn default() -> Self {
        Self {
            color: [0.72, 0.74, 0.77],
            texture: None,
            normal: None,
            normal_scale: 1.,
            metal: None,
            metallic: 0.,
            rough: None,
            roughness: 0.6,
            smooth_map: false,
            smoothness: 1.,
            occlusion: None,
            glow: None,
            glow_color: [0.; 3],
            scale: [1., 1.],
            offset: [0., 0.],
        }
    }
}

/// The surfaces of one mesh being read; the first is the plain one.
#[derive(Default)]
pub struct Palette {
    pub paints: Vec<Paint>,
    known: HashMap<String, u16>,
    pictures: HashMap<PathBuf, Option<Arc<Texture>>>,
}

impl Palette {
    pub fn new() -> Self {
        Self { paints: vec![Paint::default()], ..Default::default() }
    }

    pub fn picture(&mut self, path: &Path) -> Option<Arc<Texture>> {
        self.pictures.entry(path.to_path_buf()).or_insert_with(|| Texture::open(path).map(Arc::new)).clone()
    }

    pub fn known(&self, key: &str) -> Option<u16> {
        self.known.get(key).copied()
    }

    /// The paint called `key`, made the first time.
    pub fn paint(&mut self, key: &str, make: impl FnOnce(&mut Self) -> Option<Paint>) -> u16 {
        if let Some(&n) = self.known.get(key) {
            return n;
        }
        let n = match make(self) {
            Some(p) if self.paints.len() < MOST => {
                self.paints.push(p);
                (self.paints.len() - 1) as u16
            }
            _ => 0,
        };
        self.known.insert(key.to_string(), n);
        n
    }
}
