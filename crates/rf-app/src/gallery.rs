//! What the canvas page shows: the walk for media, code, documents and assets under a folder, their order and
//! their places on the canvas. No drawing here (that is `gallery_view`), so all of it is tested.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use image::ImageDecoder as _;
use rf_core::Entry;

use crate::icons::{self, Category};

/// The walk stops here: beyond it a canvas is no longer something to look through.
pub const MAX_ITEMS: usize = 100_000;
/// Width over height is kept in this range, so a panorama or a long screenshot is still a tile.
const RATIO: (f32, f32) = (0.4, 2.5);

#[derive(Clone)]
pub struct Item {
    pub dir: Arc<Path>,
    pub entry: Entry,
    /// Width over height (1 when it cannot be told cheaply).
    pub ratio: f32,
    pub kind: Kind,
    /// The first lines of a code or text file.
    pub snippet: Option<Arc<str>>,
}

impl Item {
    pub fn path(&self) -> PathBuf {
        self.dir.join(&*self.entry.name)
    }

}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Image,
    Video,
    Model,
    Audio,
    Code,
    Doc,
    /// Game and design files that are none of the above (materials, animations, fonts...).
    Asset,
}

impl Kind {
    pub const fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// What the canvas shows to begin with.
pub const EVERYTHING: u8 = u8::MAX;

pub fn kind_of(e: &Entry) -> Option<Kind> {
    if e.is_dir() {
        return None;
    }
    let ext = e.ext.to_ascii_lowercase();
    if matches!(&*ext, "fbx" | "obj" | "glb" | "gltf" | "stl" | "blend" | "usdz" | "dae" | "3mf" | "prefab" | "unity") {
        return Some(Kind::Model);
    }
    if matches!(
        &*ext,
        "mat" | "asset" | "anim" | "controller" | "overridecontroller" | "shadergraph" | "shadersubgraph" | "vfx" | "physicmaterial"
            | "physicsmaterial2d" | "mixer" | "playable" | "signal" | "rendertexture" | "cubemap" | "terrainlayer" | "spriteatlas"
            | "lighting" | "preset" | "inputactions" | "unitypackage" | "uasset" | "umap" | "tres" | "tscn" | "ttf" | "otf" | "ase"
            | "aseprite" | "kra" | "xcf" | "ai" | "tga" | "hdr" | "dds" | "ma" | "mb" | "max" | "c4d" | "ztl" | "spp" | "sbs" | "sbsar"
    ) {
        // (pictures the canvas cannot name by category are still pictures)
        return Some(if matches!(&*ext, "tga" | "hdr" | "dds") { Kind::Image } else { Kind::Asset });
    }
    // TypeScript far more often than a video stream
    if ext == "ts" {
        return Some(Kind::Code);
    }
    Some(match icons::category_for_ext(&ext) {
        Category::Image => Kind::Image,
        Category::Video => Kind::Video,
        Category::Audio => Kind::Audio,
        Category::Code | Category::Text => Kind::Code,
        Category::Document | Category::Spreadsheet | Category::Pdf => Kind::Doc,
        _ if matches!(&*ext, "shader" | "hlsl" | "glsl" | "cginc" | "compute" | "uxml" | "uss" | "gd") => Kind::Code,
        _ => return None,
    })
}

/// The first lines of a text file; `None` for one that is not text.
pub(crate) fn snippet_of(path: &Path) -> Option<Arc<str>> {
    use std::io::Read as _;
    let mut head = Vec::new();
    std::fs::File::open(path).ok()?.take(1500).read_to_end(&mut head).ok()?;
    if head.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(&head);
    let lines: Vec<String> = text.lines().take(24).map(|l| l.replace('\t', "  ").chars().take(90).collect()).collect();
    (!lines.is_empty()).then(|| lines.join("\n").into())
}

/// Folders that hold no one's pictures: hidden ones, packages (an app's or a photo library's
/// insides), links (loops), dependency and cache trees, and `~/Library`.
fn skip_dir(dir: &Path, e: &Entry, unity_project: bool, home: Option<&Path>) -> bool {
    e.is_hidden()
        || e.is_package()
        || e.link
        || matches!(&*e.name, "node_modules" | "target" | "__pycache__" | "venv" | "DerivedData")
        || (unity_project && &*e.name == "Library")
        || (home == Some(dir) && &*e.name == "Library")
}

/// Breadth first from `root`, a folder's own files in name order, folders in name order: what is
/// already on the canvas never moves while more is found. `found` gets one folder's media at a time.
pub fn walk(root: &Path, probe: bool, cancel: &AtomicBool, found: &mut dyn FnMut(Vec<Item>)) {
    let home = dirs::home_dir();
    let mut queue = VecDeque::from([root.to_path_buf()]);
    let mut total = 0;
    while let Some(dir) = queue.pop_front() {
        let mut entries = Vec::new();
        let cancelled = || cancel.load(Ordering::Relaxed);
        // (a folder that cannot be read is left out, not a reason to stop)
        let _ = rf_win::list_dir(&dir, 512, &cancelled, &mut |b| entries.extend(b));
        if cancelled() {
            return;
        }
        entries.sort_by(|a, b| natord::compare_ignore_case(&a.name, &b.name));
        let unity = entries.iter().any(|e| e.is_dir() && &*e.name == "ProjectSettings");
        let shared: Arc<Path> = Arc::from(dir.as_path());
        let mut media = Vec::new();
        for e in entries {
            if e.is_dir() {
                if !skip_dir(&dir, &e, unity, home.as_deref()) {
                    queue.push_back(dir.join(&*e.name));
                }
            } else if !e.is_hidden() && total + media.len() < MAX_ITEMS && let Some(kind) = kind_of(&e) {
                // (reading a cloud placeholder would download it)
                let local = probe && !e.is_cloud_placeholder();
                let ratio = match kind {
                    Kind::Image | Kind::Video if local => ratio_of(&dir.join(&*e.name)),
                    Kind::Audio => 1.8,
                    Kind::Code | Kind::Doc | Kind::Asset => 0.8,
                    _ => 1.,
                };
                let snippet = if local && (matches!(kind, Kind::Code | Kind::Asset) || matches!(&*e.ext.to_ascii_lowercase(), "csv" | "tsv")) { snippet_of(&dir.join(&*e.name)) } else { None };
                media.push(Item { dir: shared.clone(), entry: e, ratio, kind, snippet });
            }
            if cancel.load(Ordering::Relaxed) {
                return;
            }
        }
        total += media.len();
        if !media.is_empty() {
            found(media);
        }
        if total >= MAX_ITEMS {
            return;
        }
    }
}

/// From the file's header only, turned as its EXIF orientation says.
fn ratio_of(path: &Path) -> f32 {
    let read = || -> Option<f32> {
        let mut d = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.into_decoder().ok()?;
        let (mut w, mut h) = d.dimensions();
        use image::metadata::Orientation as O;
        if matches!(d.orientation().ok()?, O::Rotate90 | O::Rotate270 | O::Rotate90FlipH | O::Rotate270FlipH) {
            std::mem::swap(&mut w, &mut h);
        }
        (w > 0 && h > 0).then(|| w as f32 / h as f32)
    };
    read().map_or(1., |r| r.clamp(RATIO.0, RATIO.1))
}

/// A walk on its own thread; dropping it stops the walk.
pub struct Scan {
    cancel: Arc<AtomicBool>,
    out: Arc<Mutex<Vec<Item>>>,
    done: Arc<AtomicBool>,
    count: Arc<AtomicUsize>,
}

impl Scan {
    pub fn start(root: PathBuf) -> Self {
        let scan = Self { cancel: Default::default(), out: Default::default(), done: Default::default(), count: Default::default() };
        let (cancel, out, done, count) = (scan.cancel.clone(), scan.out.clone(), scan.done.clone(), scan.count.clone());
        std::thread::spawn(move || {
            walk(&root, true, &cancel, &mut |batch| {
                count.fetch_add(batch.len(), Ordering::Relaxed);
                out.lock().unwrap().extend(batch);
            });
            done.store(true, Ordering::Release);
        });
        scan
    }

    /// What arrived since the last call, and whether the walk is over.
    pub fn take(&self) -> (Vec<Item>, bool) {
        let done = self.done.load(Ordering::Acquire);
        (std::mem::take(&mut *self.out.lock().unwrap()), done)
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Order {
    Folder,
    Newest,
    Random,
}

/// The items on show, as indices into `items`: those of `only` (that folder, not its children),
/// in `order`. `seed` keeps a random order the same until it is shuffled again.
pub fn arrange(items: &[Item], order: Order, seed: u64, only: Option<&Path>, kinds: u8) -> Vec<u32> {
    let mut v: Vec<u32> = (0..items.len() as u32)
        .filter(|&i| {
            let it = &items[i as usize];
            only.is_none_or(|d| &*it.dir == d) && kinds & it.kind.bit() != 0
        })
        .collect();
    match order {
        Order::Folder => {}
        Order::Newest => v.sort_by_key(|&i| std::cmp::Reverse(items[i as usize].entry.modified_ms)),
        Order::Random => v.sort_by_cached_key(|&i| {
            use std::hash::{Hash, Hasher};
            let it = &items[i as usize];
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (seed, &it.dir, &it.entry.name).hash(&mut h);
            h.finish()
        }),
    }
    v
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Tile {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Masonry: equal columns about `target` wide that fill `width`, each tile in the shortest one.
/// Returns the tiles and the height of the whole canvas.
pub fn masonry(ratios: impl Iterator<Item = f32>, width: f32, target: f32, gap: f32) -> (Vec<Tile>, f32) {
    let cols = (((width + gap) / (target + gap)).floor() as usize).max(1);
    let w = ((width - gap * (cols - 1) as f32) / cols as f32).max(1.);
    let mut heights = vec![0f32; cols];
    let tiles = ratios
        .map(|r| {
            let (col, &y) = heights.iter().enumerate().min_by(|a, b| a.1.total_cmp(b.1)).expect("at least one column");
            let h = w / r;
            heights[col] = y + h + gap;
            Tile { x: col as f32 * (w + gap), y, w, h }
        })
        .collect();
    let tall = heights.iter().fold(0f32, |a, &b| a.max(b));
    (tiles, (tall - gap).max(0.))
}

/// The tile to go to from `from` with an arrow key: the nearest one that way, staying in line.
pub fn neighbour(tiles: &[Tile], from: usize, dx: i32, dy: i32) -> Option<usize> {
    let a = tiles.get(from)?;
    let mid = |t: &Tile| (t.x + t.w / 2., t.y + t.h / 2.);
    let (ax, ay) = mid(a);
    tiles
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != from)
        .filter_map(|(i, t)| {
            let (x, y) = mid(t);
            let (along, across) = if dx != 0 { ((x - ax) * dx as f32, (y - ay).abs()) } else { ((y - ay) * dy as f32, (x - ax).abs()) };
            (along > 1.).then_some((i, along + across * 3.))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::{EVERYTHING, Kind, Order, arrange, masonry, neighbour, walk};
    use std::sync::atomic::AtomicBool;

    #[test]
    fn walks_subfolders_and_leaves_out_what_is_not_a_picture_of_ones_own() {
        let root = std::env::temp_dir().join(format!("brysk-canvas-{}", std::process::id()));
        for d in ["b/deep/er/still", "node_modules", ".hidden", "Some.app/Contents"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in ["z.png", "a10.jpg", "a2.jpg", "notes.txt", ".secret.png", "b/c.mov", "b/deep/d.webp", "b/deep/er/still/m.mat", "node_modules/n.png", ".hidden/h.png", "Some.app/Contents/i.png"] {
            std::fs::write(root.join(f), b"not really").unwrap();
        }
        let mut items = Vec::new();
        walk(&root, true, &AtomicBool::new(false), &mut |b| items.extend(b));
        let names: Vec<&str> = items.iter().map(|i| &*i.entry.name).collect();
        assert_eq!(names, ["a2.jpg", "a10.jpg", "notes.txt", "z.png", "c.mov", "d.webp", "m.mat"]);
        assert_eq!(items[6].kind, Kind::Asset);
        assert_eq!(items[2].snippet.as_deref(), Some("not really"));
        assert!(items.iter().filter(|i| !matches!(i.kind, Kind::Code | Kind::Asset)).all(|i| i.ratio == 1.), "an unreadable header is a square");

        assert_eq!(arrange(&items, Order::Folder, 0, None, EVERYTHING), [0, 1, 2, 3, 4, 5, 6], "every kind is on to begin with");
        assert_eq!(arrange(&items, Order::Folder, 0, None, Kind::Video.bit()), [4], "videos only");
        assert_eq!(arrange(&items, Order::Folder, 0, Some(&root.join("b")), EVERYTHING), [4], "one folder, not its children");
        let shuffled = arrange(&items, Order::Random, 7, None, u8::MAX);
        assert_eq!(shuffled, arrange(&items, Order::Random, 7, None, u8::MAX), "the same seed holds the order");
        let mut all = shuffled.clone();
        all.sort();
        assert_eq!(all, [0, 1, 2, 3, 4, 5, 6]);

        let mut none = 0;
        walk(&root, false, &AtomicBool::new(true), &mut |b| none += b.len());
        assert_eq!(none, 0, "a cancelled walk gives nothing");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tiles_fill_the_width_and_go_to_the_shortest_column() {
        let (tiles, height) = masonry([1., 0.5, 1., 1.].into_iter(), 210., 100., 10.);
        assert_eq!(tiles.iter().map(|t| (t.x, t.y, t.h)).collect::<Vec<_>>(), [(0., 0., 100.), (110., 0., 200.), (0., 110., 100.), (110., 210., 100.)]);
        assert_eq!(height, 310.);
        assert_eq!(masonry(std::iter::empty(), 210., 100., 10.).1, 0.);
        assert_eq!(masonry([1.].into_iter(), 50., 100., 10.).0[0].w, 50., "narrower than one tile is still one column");
        assert_eq!(neighbour(&tiles, 0, 1, 0), Some(1));
        assert_eq!(neighbour(&tiles, 0, 0, 1), Some(2));
        assert_eq!(neighbour(&tiles, 0, -1, 0), None);
    }
}
