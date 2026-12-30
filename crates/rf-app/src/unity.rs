//! Unity scenes and prefabs as 3D meshes: the text YAML is read for transforms, mesh filters and
//! nested prefabs, and the meshes come from the project's model files (found by their GUIDs),
//! from the file itself, or are Unity's built-in shapes. Materials give their main picture and
//! colour; shaders and effects are not reproduced.
//!
//! Everything here is in Unity's space (left-handed, Y up) until the very end.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::models::{Soup, Surf, file_paint};
use crate::paint::{Paint, Palette};

type Tri = [[f32; 3]; 3];
/// A mesh's triangle: its corners, their places on the picture, its material slot.
#[derive(Clone, Copy)]
struct Part {
    p: Tri,
    uv: [[f32; 2]; 3],
    slot: u16,
}
/// Rows of a 3×4 matrix.
type Mat = [[f32; 4]; 3];

/// Larger files are not read at all.
pub const MAX_FILE: u64 = 700 * 1024 * 1024;
/// A scene past this many triangles is shown in part.
const MAX_TRIS: usize = 1_500_000;
const BUILT_IN: &str = "0000000000000000e000000000000000";
const DEPTH: usize = 12;

const IDENTITY: Mat = [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.]];

pub struct Built {
    pub soup: Soup,
    /// Meshes placed.
    pub meshes: usize,
    /// References that could not be turned into a mesh.
    pub missing: usize,
    pub partial: bool,
}

fn mul(a: &Mat, b: &Mat) -> Mat {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum::<f32>() + if c == 3 { a[r][3] } else { 0. }))
}

fn apply(m: &Mat, p: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
}

fn trs(t: [f32; 3], q: [f32; 4], s: [f32; 3]) -> Mat {
    let [x, y, z, w] = q;
    let n = (x * x + y * y + z * z + w * w).sqrt();
    let [x, y, z, w] = if n > 1e-6 { [x / n, y / n, z / n, w / n] } else { [0., 0., 0., 1.] };
    let r = [
        [1. - 2. * (y * y + z * z), 2. * (x * y - z * w), 2. * (x * z + y * w)],
        [2. * (x * y + z * w), 1. - 2. * (x * x + z * z), 2. * (y * z - x * w)],
        [2. * (x * z - y * w), 2. * (y * z + x * w), 1. - 2. * (x * x + y * y)],
    ];
    std::array::from_fn(|i| [r[i][0] * s[0], r[i][1] * s[1], r[i][2] * s[2], t[i]])
}

// ---------- the YAML ----------

#[derive(Clone, Copy)]
struct Doc {
    class: u32,
    stripped: bool,
    from: usize,
    to: usize,
}

struct File {
    text: String,
    docs: HashMap<i64, Doc>,
    /// Documents in file order.
    order: Vec<i64>,
    /// GameObject → its transform.
    transform_of: HashMap<i64, i64>,
}

fn parse(text: String) -> File {
    let mut heads = Vec::new();
    let mut at = 0;
    while let Some(i) = text[at..].find("--- !u!") {
        let start = at + i;
        if start == 0 || text.as_bytes()[start - 1] == b'\n' {
            heads.push(start);
        }
        at = start + 7;
    }
    let mut docs = HashMap::with_capacity(heads.len());
    let mut order = Vec::with_capacity(heads.len());
    for (n, &start) in heads.iter().enumerate() {
        let to = heads.get(n + 1).copied().unwrap_or(text.len());
        let line_end = text[start..to].find('\n').map_or(to, |i| start + i);
        let mut words = text[start + 7..line_end].split_whitespace();
        let Some(class) = words.next().and_then(|w| w.parse().ok()) else { continue };
        let Some(id) = words.next().and_then(|w| w.strip_prefix('&')).and_then(|w| w.parse().ok()) else { continue };
        let stripped = words.next() == Some("stripped");
        docs.insert(id, Doc { class, stripped, from: line_end.min(to), to });
        order.push(id);
    }
    let mut file = File { text, docs, order, transform_of: HashMap::new() };
    file.transform_of = file
        .order
        .iter()
        .filter(|id| matches!(file.docs[id].class, 4 | 224) && !file.docs[id].stripped)
        .filter_map(|&id| Some((file_id(file.field(id, "m_GameObject")?)?, id)))
        .collect();
    file
}

impl File {
    fn body(&self, id: i64) -> &str {
        self.docs.get(&id).map_or("", |d| &self.text[d.from..d.to])
    }

    /// The text after `key:` on its line (an inline map may run onto the next one).
    fn field(&self, id: i64, key: &str) -> Option<&str> {
        field(self.body(id), key)
    }
}

fn field<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    let mut at = 0;
    while let Some(i) = body[at..].find(key) {
        let start = at + i;
        let after = start + key.len();
        at = after;
        let led = body[..start].ends_with(' ') || body[..start].ends_with('\n');
        if !led || !body[after..].starts_with(':') {
            continue;
        }
        let rest = body[after + 1..].trim_start_matches(' ');
        let line = rest.find('\n').unwrap_or(rest.len());
        let end = if rest.starts_with('{') && !rest[..line].contains('}') { rest.find('}').map_or(line, |e| e + 1) } else { line };
        return Some(rest[..end].trim_end());
    }
    None
}

/// `name: value` inside `{…}`.
fn part<'a>(map: &'a str, name: &str) -> Option<&'a str> {
    map.trim_start_matches('{').trim_end_matches('}').split(',').find_map(|p| {
        let (k, v) = p.split_once(':')?;
        (k.trim() == name).then(|| v.trim())
    })
}

fn file_id(map: &str) -> Option<i64> {
    part(map, "fileID")?.parse().ok()
}

fn number(map: &str, name: &str) -> Option<f32> {
    part(map, name)?.parse().ok()
}

/// Changes a prefab instance makes to the objects of its source, by their fileID.
type Changes = HashMap<i64, HashMap<String, String>>;

fn changes_of(file: &File, instance: i64) -> Changes {
    let mut out = Changes::new();
    let (mut target, mut path) = (None, String::new());
    let mut value = String::new();
    for line in file.body(instance).lines() {
        let line = line.trim_start();
        if let Some(t) = line.strip_prefix("- target: ") {
            target = file_id(t);
            path.clear();
        } else if let Some(p) = line.strip_prefix("propertyPath: ") {
            path = p.trim().to_string();
        } else if let Some(v) = line.strip_prefix("value:") {
            value = v.trim().to_string();
        } else if let Some(r) = line.strip_prefix("objectReference: ") {
            if let Some(t) = target.filter(|_| !path.is_empty()) {
                let v = if value.is_empty() || path == "m_Mesh" { r.to_string() } else { std::mem::take(&mut value) };
                out.entry(t).or_default().insert(path.clone(), v);
            }
            value.clear();
        }
    }
    out
}

fn vector(file: &File, changes: &Changes, id: i64, key: &str, names: &[&str], rest: f32) -> Vec<f32> {
    let map = file.field(id, key);
    names
        .iter()
        .map(|n| {
            let changed = changes.get(&id).and_then(|c| c.get(&format!("{key}.{n}"))).and_then(|v| v.parse().ok());
            changed.or_else(|| map.and_then(|m| number(m, n))).unwrap_or(if *n == "w" { 1. } else { rest })
        })
        .collect()
}

fn switch(file: &File, changes: &Changes, id: i64, key: &str) -> bool {
    changes.get(&id).and_then(|c| c.get(key)).map(String::as_str).or_else(|| file.field(id, key)).is_none_or(|v| v != "0")
}

// ---------- materials ----------

/// The guids a renderer names, slot by slot, with a prefab instance's replacements.
fn materials_of(file: &File, changes: &Changes, renderer: i64) -> Vec<String> {
    let guid = |map: &str| part(map, "guid").unwrap_or_default().to_string();
    let body = file.body(renderer);
    let mut out: Vec<String> = body
        .split_once("m_Materials:")
        .map(|(_, rest)| rest.lines().skip(1).map(str::trim_start).take_while(|l| l.starts_with("- {")).map(|l| guid(&l[2..])).collect())
        .unwrap_or_default();
    if let Some(set) = changes.get(&renderer) {
        for (i, slot) in out.iter_mut().enumerate() {
            if let Some(v) = set.get(&format!("m_Materials.Array.data[{i}]")) {
                *slot = guid(v);
            }
        }
    }
    out
}

/// A .mat file's maps and numbers, by the names Unity's own shaders (URP, built-in, HDRP) and
/// common asset packs use.
fn unity_paint(text: &str, index: &Index, paints: &mut Palette) -> Paint {
    let pair = |line: &str, x: &str, y: &str| Some([number(line, x)?, number(line, y)?]);
    let mut slot = |names: &[&str]| {
        names.iter().find_map(|name| {
            let (_, rest) = text.split_once(&format!("- {name}:\n"))?;
            let mut lines = rest.lines().map(str::trim);
            let guid = lines.next()?.strip_prefix("m_Texture: ").and_then(|m| part(m, "guid"))?;
            let Some(file) = index.get(guid) else {
                log::warn!("unity: {name}: nothing in the project has guid {guid} ({} assets listed)", index.len());
                return None;
            };
            let Some(picture) = paints.picture(file) else {
                log::warn!("unity: {name}: no picture from {}", file.display());
                return None;
            };
            let scale = lines.next().and_then(|l| pair(l.strip_prefix("m_Scale: ")?, "x", "y")).unwrap_or([1.; 2]);
            let offset = lines.next().and_then(|l| pair(l.strip_prefix("m_Offset: ")?, "x", "y")).unwrap_or([0.; 2]);
            Some((picture, scale, offset))
        })
    };
    let float = |name: &str| text.split_once(&format!("- {name}: "))?.1.lines().next()?.trim().parse::<f32>().ok();
    let color = |name: &str| {
        let map = text.split_once(&format!("- {name}: "))?.1.lines().next()?;
        Some([number(map, "r")?, number(map, "g")?, number(map, "b")?])
    };

    let mut out = Paint::default();
    if let Some((picture, scale, offset)) = slot(&["_BaseMap", "_MainTex", "_BaseColorMap", "_Albedo", "_AlbedoMap", "_Diffuse"]) {
        (out.texture, out.scale, out.offset) = (Some(picture), scale, offset);
    }
    out.color = color("_BaseColor").or_else(|| color("_Color")).unwrap_or(if out.texture.is_some() { [1.; 3] } else { out.color }).map(|c| c.clamp(0., 1.));
    out.normal = slot(&["_BumpMap", "_NormalMap", "_Normal"]).map(|s| s.0);
    out.normal_scale = float("_BumpScale").or_else(|| float("_NormalScale")).unwrap_or(1.);
    out.metallic = float("_Metallic").unwrap_or(0.);
    let smoothness = float("_Smoothness").or_else(|| float("_Glossiness")).or_else(|| float("_GlossMapScale")).unwrap_or(0.5);
    out.roughness = 1. - smoothness.clamp(0., 1.);
    out.smoothness = smoothness.clamp(0., 1.);
    if let Some((mask, ..)) = slot(&["_MaskMap"]) {
        // HDRP's packed map: metal, occlusion, detail, smoothness
        (out.metal, out.occlusion, out.rough) = (Some((mask.clone(), 0)), Some((mask.clone(), 1)), Some((mask, 3)));
        (out.smooth_map, out.smoothness, out.metallic) = (true, 1., 1.);
    } else if let Some((gloss, ..)) = slot(&["_MetallicGlossMap", "_MetallicMap"]) {
        // metal in red, smoothness in alpha (or in the base map's alpha)
        let from_base = float("_SmoothnessTextureChannel") == Some(1.);
        out.rough = if from_base { out.texture.clone().map(|t| (t, 3)) } else { Some((gloss.clone(), 3)) };
        out.metal = Some((gloss, 0));
        (out.smooth_map, out.metallic) = (true, 1.);
    }
    if let Some((occlusion, ..)) = slot(&["_OcclusionMap"]) {
        out.occlusion = Some((occlusion, 1));
    }
    out.glow = slot(&["_EmissionMap", "_EmissiveColorMap", "_Emission"]).map(|s| s.0);
    // (Unity's own shaders only glow with the keyword on)
    if out.glow.is_some() || text.contains("_EMISSION") {
        out.glow_color = color("_EmissionColor").or_else(|| color("_EmissiveColor")).unwrap_or([0.; 3]);
    }
    out
}

/// For a model file inside a Unity project: the material Unity would dress `name` in. That is the
/// import settings' replacement, else a .mat of that name (or the model's) beside the model.
pub fn material_beside(model: &Path, name: &str, paints: &mut Palette) -> Option<u16> {
    let meta = read_local(format!("{}.meta", model.display())).ok()?;
    let dir = model.parent()?;
    let replaced = meta.split_once(&format!("name: {name}\n")).and_then(|(_, rest)| {
        let map = rest.lines().find_map(|l| l.trim().strip_prefix("second: "))?;
        index_of(model).get(part(map, "guid")?).cloned()
    });
    let stem = model.file_stem()?.to_string_lossy().into_owned();
    let found = replaced.filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mat"))).or_else(|| {
        [name, stem.as_str()].iter().flat_map(|n| [dir.join(format!("{n}.mat")), dir.join("Materials").join(format!("{n}.mat"))]).find(|p| p.is_file())
    })?;
    let text = read_local(&found).ok()?;
    let index = index_of(model);
    Some(paints.paint(&found.to_string_lossy(), |paints| Some(unity_paint(&text, &index, paints))))
}

// ---------- the project ----------

/// GUID → file, for the models, prefabs and mesh assets of one project.
type Index = Arc<HashMap<String, PathBuf>>;

fn project_of(path: &Path) -> Option<PathBuf> {
    path.ancestors().find(|a| a.file_name().is_some_and(|n| n == "Assets" || n == "Packages")).and_then(Path::parent).map(Path::to_path_buf)
}

fn index_of(path: &Path) -> Index {
    static KEPT: Mutex<Option<HashMap<PathBuf, Index>>> = Mutex::new(None);
    let Some(root) = project_of(path) else { return Default::default() };
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = kept.get_or_insert_default().get(&root) {
        return i.clone();
    }
    let mut out = HashMap::new();
    let mut unread: Option<(usize, String)> = None;
    let mut failed = |what: &Path, e: std::io::Error| {
        let first = unread.get_or_insert_with(|| (0, format!("{}: {e}", what.display())));
        first.0 += 1;
    };
    let mut dirs = vec![root.join("Assets"), root.join("Packages"), root.join("Library/PackageCache")];
    while let Some(dir) = dirs.pop() {
        let entries = match patiently(|| std::fs::read_dir(&dir)) {
            Ok(e) => e,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    failed(&dir, e);
                }
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    failed(&dir, e);
                    continue;
                }
            };
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push(path);
                continue;
            }
            let Some(asset) = path.to_str().and_then(|p| p.strip_suffix(".meta")) else { continue };
            let lower = asset.to_ascii_lowercase();
            if ![".fbx", ".obj", ".prefab", ".asset", ".mat", ".png", ".jpg", ".jpeg", ".tga", ".tif", ".tiff", ".psd", ".bmp"].iter().any(|e| lower.ends_with(e)) {
                continue;
            }
            use std::io::Read as _;
            let mut head = [0u8; 200];
            if crate::file_viewer::cloud_only(&path) {
                continue;
            }
            let n = match patiently(|| std::fs::File::open(&path).and_then(|mut f| f.read(&mut head))) {
                Ok(n) => n,
                Err(e) => {
                    failed(&path, e);
                    continue;
                }
            };
            if let Some(guid) = String::from_utf8_lossy(&head[..n]).lines().find_map(|l| l.strip_prefix("guid: ")) {
                out.insert(guid.trim().to_string(), PathBuf::from(asset));
            }
        }
    }
    let out: Index = Arc::new(out);
    match unread {
        // (an incomplete list is not kept: the next model asks again)
        Some((n, first)) => log::warn!("unity: {n} files or folders of {} could not be read, first {first}", root.display()),
        None => {
            kept.get_or_insert_default().insert(root, out.clone());
        }
    }
    out
}

/// A file's text, unless it is only in the cloud.
fn read_local(path: impl AsRef<std::path::Path>) -> std::io::Result<String> {
    let path = path.as_ref();
    if crate::file_viewer::cloud_only(path) {
        return Err(std::io::ErrorKind::WouldBlock.into());
    }
    std::fs::read_to_string(path)
}

/// Tries again for a while when the process has run out of open files (thumbnails being made at
/// the same time can use them all up).
fn patiently<T>(mut f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    for _ in 0..200 {
        match f() {
            Err(e) if matches!(e.raw_os_error(), Some(23 | 24)) => std::thread::sleep(std::time::Duration::from_millis(15)),
            other => return other,
        }
    }
    f()
}

// ---------- meshes ----------

struct Node {
    name: String,
    /// The mesh in its own space, sized in metres.
    local: Vec<Part>,
    /// For each material slot: the project's material standing in for it, else the file's own look.
    worn: Vec<Slot>,
    /// Where the node stands in the model.
    world: Mat,
    top: bool,
}

#[derive(Clone)]
enum Slot {
    Project(String),
    Own(u16),
}

struct Model {
    nodes: Vec<Node>,
    /// fileID → mesh name, as the import settings list them.
    names: HashMap<i64, String>,
}

/// Right-handed to Unity's space and back again: x is mirrored and the winding turned.
fn mirror(t: Tri) -> Tri {
    let f = |p: [f32; 3]| [-p[0], p[1], p[2]];
    [f(t[0]), f(t[2]), f(t[1])]
}

fn mirror_mat(m: &Mat) -> Mat {
    std::array::from_fn(|r| std::array::from_fn(|c| if (r == 0) != (c == 0) { -m[r][c] } else { m[r][c] }))
}

fn load_model(path: &Path, paints: &mut Palette) -> Option<Model> {
    if std::fs::metadata(path).ok()?.len() > 250 * 1024 * 1024 {
        return None;
    }
    let opts = ufbx::LoadOpts { target_unit_meters: 1.0, space_conversion: ufbx::SpaceConversion::ModifyGeometry, ..Default::default() };
    let scene = match ufbx::load_file(path.to_str()?, opts) {
        Ok(s) => s,
        Err(e) => {
            log::warn!("unity: {}: {}", path.display(), &*e.description);
            return None;
        }
    };
    let meta = read_local(format!("{}.meta", path.display())).unwrap_or_default();
    let scale: f32 = meta.lines().find_map(|l| l.trim().strip_prefix("globalScale: ")?.parse().ok()).unwrap_or(1.);
    let mut names = HashMap::new();
    // the import settings' "use this material instead": name → guid
    let mut instead = HashMap::new();
    let mut named = None;
    for line in meta.lines().map(str::trim) {
        if let Some(n) = line.strip_prefix("name: ") {
            named = Some(n);
        } else if let (Some(n), Some(map)) = (named, line.strip_prefix("second: ")) {
            if let Some(guid) = part(map, "guid") {
                instead.insert(n.to_string(), guid.to_string());
            }
            named = None;
        }
    }
    let mut lines = meta.lines().map(str::trim).peekable();
    while let Some(line) = lines.next() {
        // the newer table: "43: <id>" then "second: <name>"; the older: "<id>: <name>"
        if let Some(id) = line.strip_prefix("43: ").and_then(|v| v.parse().ok()) {
            if let Some(name) = lines.peek().and_then(|l| l.strip_prefix("second: ")) {
                names.insert(id, name.to_string());
            }
        } else if let Some((id, name)) = line.split_once(": ") {
            if let Ok(id) = id.parse::<i64>() {
                if (4_300_000..4_400_000).contains(&id) {
                    names.insert(id, name.to_string());
                }
            }
        }
    }
    let mut nodes = Vec::new();
    for node in &scene.nodes {
        let Some(mesh) = &node.mesh else { continue };
        let at = |i: u32| {
            let p = mesh.vertex_position[i as usize];
            [p.x as f32 * scale, p.y as f32 * scale, p.z as f32 * scale]
        };
        let materials = if node.materials.len() > 0 { &node.materials } else { &mesh.materials };
        // Unity makes a submesh for each material that has faces, in the file's order
        let mut used: Vec<u32> = mesh.face_material.iter().copied().collect();
        used.sort_unstable();
        used.dedup();
        let worn: Vec<Slot> = used
            .iter()
            .filter_map(|&m| materials.get(m as usize))
            .map(|m| {
                instead.get(&*m.element.name).map_or_else(|| Slot::Own(material_beside(path, &m.element.name, paints).unwrap_or_else(|| file_paint(m, path, paints))), |g| Slot::Project(g.clone()))
            })
            .collect();
        let uv = |i: u32| {
            if !mesh.vertex_uv.exists {
                return [0., 0.];
            }
            let t = mesh.vertex_uv[i as usize];
            [t.x as f32, t.y as f32]
        };
        let mut local = Vec::new();
        for (n, face) in mesh.faces.iter().enumerate() {
            let slot = mesh.face_material.get(n).and_then(|m| used.binary_search(m).ok()).unwrap_or(0) as u16;
            for i in 1..face.num_indices.saturating_sub(1) {
                let c = [face.index_begin, face.index_begin + i, face.index_begin + i + 1];
                let [a, b, d] = c.map(uv);
                // (mirroring turns the winding: the corners' picture places turn with it)
                local.push(Part { p: mirror(c.map(at)), uv: [a, d, b], slot });
            }
            if local.len() >= MAX_TRIS {
                break;
            }
        }
        let w = &node.geometry_to_world;
        let world: Mat = [
            [w.m00 as f32, w.m01 as f32, w.m02 as f32, w.m03 as f32 * scale],
            [w.m10 as f32, w.m11 as f32, w.m12 as f32, w.m13 as f32 * scale],
            [w.m20 as f32, w.m21 as f32, w.m22 as f32, w.m23 as f32 * scale],
        ];
        let top = node.parent.as_ref().is_none_or(|p| p.is_root);
        nodes.push(Node { name: node.element.name.to_string(), local, worn, world: mirror_mat(&world), top });
    }
    Some(Model { nodes, names })
}

/// xxHash64 with seed 0, which newer Unity versions make mesh fileIDs with.
fn xxh64(data: &[u8]) -> u64 {
    const P1: u64 = 0x9E3779B185EBCA87;
    const P2: u64 = 0xC2B2AE3D27D4EB4F;
    const P3: u64 = 0x165667B19E3779F9;
    const P4: u64 = 0x85EBCA77C2B2AE63;
    const P5: u64 = 0x27D4EB2F165667C5;
    let round = |a: u64, v: u64| a.wrapping_add(v.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1);
    let word = |b: &[u8]| u64::from_le_bytes(b[..8].try_into().expect("eight bytes"));
    let mut rest = data;
    let mut h = if rest.len() >= 32 {
        let mut v = [P1.wrapping_add(P2), P2, 0, 0u64.wrapping_sub(P1)];
        while rest.len() >= 32 {
            for (k, v) in v.iter_mut().enumerate() {
                *v = round(*v, word(&rest[k * 8..]));
            }
            rest = &rest[32..];
        }
        let mut h = v[0].rotate_left(1).wrapping_add(v[1].rotate_left(7)).wrapping_add(v[2].rotate_left(12)).wrapping_add(v[3].rotate_left(18));
        for v in v {
            h = (h ^ round(0, v)).wrapping_mul(P1).wrapping_add(P4);
        }
        h
    } else {
        P5
    };
    h = h.wrapping_add(data.len() as u64);
    while rest.len() >= 8 {
        h = (h ^ round(0, word(rest))).rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
        rest = &rest[8..];
    }
    if rest.len() >= 4 {
        let v = u64::from(u32::from_le_bytes(rest[..4].try_into().expect("four bytes")));
        h = (h ^ v.wrapping_mul(P1)).rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
        rest = &rest[4..];
    }
    for &b in rest {
        h = (h ^ u64::from(b).wrapping_mul(P5)).rotate_left(11).wrapping_mul(P1);
    }
    h = (h ^ (h >> 33)).wrapping_mul(P2);
    h = (h ^ (h >> 29)).wrapping_mul(P3);
    h ^ (h >> 32)
}

impl Model {
    /// The node a fileID means; `object` is the name of the GameObject asking.
    fn node(&self, id: i64, object: &str) -> Option<&Node> {
        if self.nodes.len() == 1 {
            return self.nodes.first();
        }
        let named = |n: &str| self.nodes.iter().find(|node| node.name == n);
        self.names.get(&id).and_then(|n| named(n)).or_else(|| self.nodes.iter().find(|n| xxh64(format!("Type:Mesh->{}0", n.name).as_bytes()) as i64 == id)).or_else(|| named(object))
    }
}

fn hex(text: &str) -> Vec<u8> {
    let digit = |c: u8| match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => 0,
    };
    text.as_bytes().chunks_exact(2).map(|p| digit(p[0]) << 4 | digit(p[1])).collect()
}

/// A mesh written into a scene or an asset file.
fn inline_mesh(file: &File, id: i64) -> Option<Vec<Part>> {
    const SIZES: [usize; 12] = [4, 2, 1, 1, 2, 2, 1, 1, 2, 2, 4, 4];
    let body = file.body(id);
    let count: usize = field(body, "m_VertexCount")?.parse().ok()?;
    if count == 0 {
        return Some(Vec::new());
    }
    let data = hex(field(body, "_typelessdata")?);
    let indices = hex(field(body, "m_IndexBuffer")?);
    let wide = field(body, "m_IndexFormat") == Some("1");
    // channels: stream, offset, format, dimension
    let channels = body.split("m_Channels:").nth(1)?.split("m_DataSize:").next()?;
    let mut list = Vec::new();
    for chunk in channels.split("- stream: ").skip(1) {
        let n = |key: &str| field(chunk, key).and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
        let stream: usize = chunk.lines().next()?.trim().parse().ok()?;
        list.push((stream, n("offset"), n("format"), n("dimension") & 0xF));
    }
    let &(stream, offset, format, dimension) = list.first()?;
    if format != 0 || dimension < 3 || stream != 0 {
        return None;
    }
    let stride = list.iter().filter(|c| c.0 == 0 && c.3 > 0).map(|c| c.1 + SIZES.get(c.2).copied().unwrap_or(4) * c.3).max()?;
    let point = |i: usize| -> Option<[f32; 3]> {
        if i >= count {
            return None;
        }
        let at = i * stride + offset;
        let b = data.get(at..at + 12)?;
        Some(std::array::from_fn(|k| f32::from_le_bytes(b[k * 4..k * 4 + 4].try_into().expect("four bytes"))))
    };
    // the first picture coordinates (channel 4), in whichever stream they are
    let stride_of = |s: usize| list.iter().filter(|c| c.0 == s && c.3 > 0).map(|c| c.1 + SIZES.get(c.2).copied().unwrap_or(4) * c.3).max().unwrap_or(0);
    let uv = |i: usize| -> [f32; 2] {
        let Some(&(s, off, format, dim)) = list.get(4) else { return [0., 0.] };
        if format != 0 || dim < 2 || i >= count {
            return [0., 0.];
        }
        let start: usize = (0..s).map(|k| (stride_of(k) * count + 15) & !15).sum();
        let at = start + i * stride_of(s) + off;
        data.get(at..at + 8).map_or([0., 0.], |b| [0, 4].map(|k| f32::from_le_bytes([b[k], b[k + 1], b[k + 2], b[k + 3]])))
    };
    let size = if wide { 4 } else { 2 };
    let all: Vec<usize> = indices.chunks_exact(size).map(|c| if wide { u32::from_le_bytes([c[0], c[1], c[2], c[3]]) as usize } else { u16::from_le_bytes([c[0], c[1]]) as usize }).collect();
    let mut out = Vec::new();
    let subs = body.split("m_SubMeshes:").nth(1)?.split("m_Shapes:").next()?;
    for (slot, sub) in subs.split("firstByte: ").skip(1).enumerate() {
        let first: usize = sub.lines().next()?.trim().parse::<usize>().ok()? / size;
        let n: usize = field(sub, "indexCount")?.parse().ok()?;
        let base: usize = field(sub, "baseVertex").and_then(|v| v.parse().ok()).unwrap_or(0);
        if field(sub, "topology").is_some_and(|t| t != "0") {
            continue;
        }
        for t in all.get(first..first + n)?.chunks_exact(3) {
            if let (Some(a), Some(b), Some(c)) = (point(t[0] + base), point(t[1] + base), point(t[2] + base)) {
                out.push(Part { p: [a, b, c], uv: t.try_into().map(|t: [usize; 3]| t.map(|i| uv(i + base))).unwrap_or_default(), slot: slot as u16 });
            }
        }
    }
    Some(out)
}

/// Unity's own cube, sphere, capsule, cylinder, plane and quad.
fn built_in(id: i64) -> Option<Vec<Part>> {
    use std::f32::consts::{PI, TAU};
    // a surface of rows × columns, facing out
    let surface = |rows: usize, cols: usize, at: &dyn Fn(f32, f32) -> [f32; 3]| {
        let mut out = Vec::new();
        for r in 0..rows {
            for c in 0..cols {
                let p = |r: usize, c: usize| at(r as f32 / rows as f32, c as f32 / cols as f32);
                let (a, b, d, e) = (p(r, c), p(r, c + 1), p(r + 1, c), p(r + 1, c + 1));
                out.push([a, d, e]);
                out.push([a, e, b]);
            }
        }
        out
    };
    let ball = |half: f32| {
        surface(12, 24, &move |v, u| {
            let (lat, lon) = (PI * v, TAU * u);
            let y = 0.5 * lat.cos();
            [0.5 * lat.sin() * lon.sin(), y + if v <= 0.5 { half } else { -half }, 0.5 * lat.sin() * lon.cos()]
        })
    };
    let tris = match id {
        10202 => {
            let mut out = Vec::new();
            for axis in 0..3 {
                for side in [-0.5f32, 0.5] {
                    let p = |u: f32, v: f32| {
                        let mut p = [0.; 3];
                        p[axis] = side;
                        p[(axis + 1) % 3] = u;
                        p[(axis + 2) % 3] = v;
                        p
                    };
                    let (a, b, c, d) = (p(-0.5, -0.5), p(0.5, -0.5), p(0.5, 0.5), p(-0.5, 0.5));
                    out.extend(if side > 0. { [[a, b, c], [a, c, d]] } else { [[a, c, b], [a, d, c]] });
                }
            }
            out
        }
        10207 => ball(0.),
        10208 => ball(0.5),
        10206 => {
            let mut out = surface(1, 24, &|v, u| [0.5 * (TAU * u).sin(), 1. - 2. * v, 0.5 * (TAU * u).cos()]);
            for y in [1f32, -1.] {
                for k in 0..24 {
                    let p = |k: usize| [0.5 * (TAU * k as f32 / 24.).sin(), y, 0.5 * (TAU * k as f32 / 24.).cos()];
                    out.push(if y > 0. { [[0., y, 0.], p(k), p(k + 1)] } else { [[0., y, 0.], p(k + 1), p(k)] });
                }
            }
            out
        }
        10209 => surface(10, 10, &|v, u| [u * 10. - 5., 0., v * 10. - 5.]),
        10210 => surface(1, 1, &|v, u| [u - 0.5, 0.5 - v, 0.]),
        _ => return None,
    };
    Some(tris.into_iter().map(|p| Part { p, uv: [[0., 0.]; 3], slot: 0 }).collect())
}

// ---------- putting it together ----------

struct Build {
    index: Index,
    files: HashMap<PathBuf, Option<Arc<File>>>,
    models: HashMap<PathBuf, Option<Arc<Model>>>,
    meshes: HashMap<(PathBuf, i64), Option<Arc<Vec<Part>>>>,
    out: Built,
}

impl Build {
    fn file(&mut self, path: &Path) -> Option<Arc<File>> {
        if let Some(f) = self.files.get(path) {
            return f.clone();
        }
        let file = std::fs::metadata(path)
            .ok()
            .filter(|m| m.len() <= MAX_FILE)
            .and_then(|_| (!crate::file_viewer::cloud_only(path)).then(|| std::fs::read(path).ok()).flatten())
            .filter(|b| b.starts_with(b"%YAML"))
            .map(|b| Arc::new(parse(String::from_utf8_lossy(&b).into_owned())));
        self.files.insert(path.to_path_buf(), file.clone());
        file
    }

    fn model(&mut self, path: &Path) -> Option<Arc<Model>> {
        if let Some(m) = self.models.get(path) {
            return m.clone();
        }
        let model = load_model(path, &mut self.out.soup.paints).map(Arc::new);
        self.models.insert(path.to_path_buf(), model.clone());
        model
    }

    /// A project material's paint.
    fn material(&mut self, guid: &str) -> u16 {
        if let Some(n) = self.out.soup.paints.known(guid) {
            return n;
        }
        let file = self.index.get(guid).cloned().filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mat")));
        let text = file.and_then(|p| read_local(p).ok());
        let index = self.index.clone();
        self.out.soup.paints.paint(guid, |paints| Some(unity_paint(&text?, &index, paints)))
    }

    /// The paints for a mesh's slots: the renderer's materials where it names them.
    fn worn(&mut self, renderer: &[String], own: &[Slot]) -> Vec<u16> {
        (0..renderer.len().max(own.len()))
            .map(|i| match (renderer.get(i).filter(|g| self.index.contains_key(*g)), own.get(i)) {
                (Some(g), _) => self.material(g),
                (None, Some(Slot::Project(g))) => self.material(g),
                (None, Some(Slot::Own(n))) => *n,
                (None, None) => 0,
            })
            .collect()
    }

    fn push(&mut self, tris: &[Part], worn: &[u16], m: &Mat) {
        let room = MAX_TRIS.saturating_sub(self.out.soup.tris.len());
        self.out.partial |= tris.len() > room;
        // (a mirrored transform turns the faces over)
        let c = |i: usize| [m[0][i], m[1][i], m[2][i]];
        let (x, y, z) = (c(0), c(1), c(2));
        let flipped = x[0] * (y[1] * z[2] - y[2] * z[1]) - y[0] * (x[1] * z[2] - x[2] * z[1]) + z[0] * (x[1] * y[2] - x[2] * y[1]) < 0.;
        for t in tris.iter().take(room) {
            let [a, b, c] = t.p.map(|p| apply(m, p));
            let [x, y, z] = t.uv;
            let paint = worn.get(usize::from(t.slot)).or_else(|| worn.last()).copied().unwrap_or(0);
            self.out.soup.tris.push(if flipped { [a, c, b] } else { [a, b, c] });
            self.out.soup.surf.push(Surf { uv: if flipped { [x, z, y] } else { [x, y, z] }, paint });
        }
    }

    /// World matrix and activity of the transform `id`, wherever nested it is.
    fn world(&mut self, file: &File, changes: &Changes, root: (Mat, bool), id: i64, depth: usize) -> Option<(Mat, bool)> {
        if id == 0 {
            return Some(root);
        }
        if depth > DEPTH * 8 {
            return None;
        }
        match file.docs.get(&id).copied() {
            Some(d) if d.stripped => {
                let instance = file_id(file.field(id, "m_PrefabInstance")?)?;
                let source = file_id(file.field(id, "m_CorrespondingSourceObject")?)?;
                self.inside(file, changes, root, instance, source, depth)
            }
            Some(_) => {
                let father = file.field(id, "m_Father").and_then(file_id).unwrap_or(0);
                let (parent, on) = self.world(file, changes, root, father, depth + 1)?;
                let t = vector(file, changes, id, "m_LocalPosition", &["x", "y", "z"], 0.);
                let q = vector(file, changes, id, "m_LocalRotation", &["x", "y", "z", "w"], 0.);
                let s = vector(file, changes, id, "m_LocalScale", &["x", "y", "z"], 1.);
                let local = trs([t[0], t[1], t[2]], [q[0], q[1], q[2], q[3]], [s[0], s[1], s[2]]);
                let active = file.field(id, "m_GameObject").and_then(file_id).is_none_or(|go| switch(file, changes, go, "m_IsActive"));
                Some((mul(&parent, &local), on && active))
            }
            // an object of a prefab nested inside this one goes by the two ids combined
            None => {
                let instances: Vec<i64> = file.order.iter().copied().filter(|i| file.docs[i].class == 1001).collect();
                instances.into_iter().find_map(|i| self.inside(file, changes, root, i, (id ^ i) & i64::MAX, depth + 1))
            }
        }
    }

    fn source_of(&self, file: &File, instance: i64) -> Option<PathBuf> {
        let map = file.field(instance, "m_SourcePrefab").or_else(|| file.field(instance, "m_ParentPrefab"))?;
        self.index.get(part(map, "guid")?).cloned()
    }

    /// The instance's changes, with those made to it from further out.
    fn changes_for(&self, file: &File, outer: &Changes, instance: i64) -> Changes {
        let mut changes = changes_of(file, instance);
        for (&id, set) in outer {
            if !file.docs.contains_key(&id) {
                changes.entry((id ^ instance) & i64::MAX).or_default().extend(set.clone());
            }
        }
        changes
    }

    fn inside(&mut self, file: &File, outer: &Changes, root: (Mat, bool), instance: i64, id: i64, depth: usize) -> Option<(Mat, bool)> {
        let path = self.source_of(file, instance)?;
        let source = self.file(&path)?;
        if !source.docs.contains_key(&id) && !source.order.iter().any(|i| source.docs[i].class == 1001) {
            return None;
        }
        let parent = file.field(instance, "m_TransformParent").and_then(file_id).unwrap_or(0);
        let parent = self.world(file, outer, root, parent, depth + 1)?;
        let changes = self.changes_for(file, outer, instance);
        self.world(&source, &changes, parent, id, depth + 8)
    }

    fn emit(&mut self, path: &Path, file: &File, changes: &Changes, root: (Mat, bool), depth: usize) {
        // which GameObjects have their renderer switched off
        let off: Vec<i64> = file
            .order
            .iter()
            .filter(|&&id| file.docs[&id].class == 23 && !switch(file, changes, id, "m_Enabled"))
            .filter_map(|&id| file.field(id, "m_GameObject").and_then(file_id))
            .collect();
        let renderers: HashMap<i64, i64> = file
            .order
            .iter()
            .filter(|&&id| file.docs[&id].class == 23)
            .filter_map(|&id| Some((file.field(id, "m_GameObject").and_then(file_id)?, id)))
            .collect();
        for &id in &file.order {
            if self.out.soup.tris.len() >= MAX_TRIS {
                self.out.partial = true;
                return;
            }
            let doc = file.docs[&id];
            if doc.stripped {
                continue;
            }
            match doc.class {
                33 | 137 => {
                    let Some(object) = file.field(id, "m_GameObject").and_then(file_id) else { continue };
                    let Some(&transform) = file.transform_of.get(&object) else { continue };
                    if off.contains(&object) || (doc.class == 137 && !switch(file, changes, id, "m_Enabled")) {
                        continue;
                    }
                    let Some((world, true)) = self.world(file, changes, root, transform, 0) else { continue };
                    let mesh = changes.get(&id).and_then(|c| c.get("m_Mesh")).map(String::as_str).or_else(|| file.field(id, "m_Mesh"));
                    let Some(mesh) = mesh.map(str::to_string) else { continue };
                    let Some(mesh_id) = file_id(&mesh).filter(|i| *i != 0) else { continue };
                    let name = file.field(object, "m_Name").unwrap_or_default().to_string();
                    match self.mesh(path, file, &mesh, mesh_id, &name) {
                        Some((tris, _)) if tris.is_empty() => {}
                        Some((tris, own)) => {
                            // the renderer on the same object says what it wears
                            let renderer = match doc.class {
                                137 => Some(id),
                                _ => renderers.get(&object).copied(),
                            };
                            let materials = renderer.map(|r| materials_of(file, changes, r)).unwrap_or_default();
                            let worn = self.worn(&materials, &own);
                            self.push(&tris, &worn, &world);
                            self.out.meshes += 1;
                        }
                        None => self.out.missing += 1,
                    }
                }
                1001 if depth < DEPTH => {
                    let parent = file.field(id, "m_TransformParent").and_then(file_id).unwrap_or(0);
                    let Some(parent) = self.world(file, changes, root, parent, 0) else { continue };
                    let Some(source) = self.source_of(file, id) else {
                        // (a variant of something that isn't in the project any more)
                        self.out.missing += usize::from(file.field(id, "m_SourcePrefab").is_some());
                        continue;
                    };
                    let inner = self.changes_for(file, changes, id);
                    if source.extension().is_some_and(|e| e.eq_ignore_ascii_case("prefab")) {
                        if let Some(f) = self.file(&source) {
                            self.emit(&source, &f, &inner, parent, depth + 1);
                        }
                    } else {
                        self.place_model(&source, &inner, parent);
                    }
                }
                _ => {}
            }
        }
    }

    /// A model file used as a prefab: all of it, standing where the instance's changes put it.
    fn place_model(&mut self, path: &Path, changes: &Changes, (parent, on): (Mat, bool)) {
        let Some(model) = self.model(path) else {
            self.out.missing += 1;
            return;
        };
        if !on || changes.values().any(|c| c.get("m_IsActive").is_some_and(|v| v == "0")) {
            return;
        }
        // the root is the object whose place the instance records
        let root = changes.values().find(|c| c.contains_key("m_LocalPosition.x"));
        let get = |key: &str, rest: f32| root.and_then(|c| c.get(key)).and_then(|v| v.parse().ok()).unwrap_or(rest);
        let at = ["x", "y", "z"].map(|k| get(&format!("m_LocalPosition.{k}"), 0.));
        let single = model.nodes.len() == 1 && model.nodes[0].top;
        // a model of one object is that object: the instance's rotation and size replace its own
        let own = if single { model.nodes[0].world } else { IDENTITY };
        let turned = root.is_some_and(|c| c.contains_key("m_LocalRotation.w"));
        let q = ["x", "y", "z", "w"].map(|k| get(&format!("m_LocalRotation.{k}"), if k == "w" { 1. } else { 0. }));
        let length = |c: usize| (0..3).map(|r| own[r][c] * own[r][c]).sum::<f32>().sqrt().max(1e-6);
        let s = ["x", "y", "z"].into_iter().enumerate().map(|(i, k)| get(&format!("m_LocalScale.{k}"), length(i))).collect::<Vec<_>>();
        let rotation = if turned {
            trs(at, q, [s[0], s[1], s[2]])
        } else {
            let mut m: Mat = std::array::from_fn(|r| std::array::from_fn(|c| if c < 3 { own[r][c] / length(c) * s[c] } else { 0. }));
            (0..3).for_each(|r| m[r][3] = at[r]);
            m
        };
        let base = mul(&parent, &rotation);
        for node in &model.nodes {
            let world = if single { base } else { mul(&base, &node.world) };
            let worn = self.worn(&[], &node.worn);
            self.push(&node.local, &worn, &world);
            self.out.meshes += 1;
        }
    }

    fn mesh(&mut self, path: &Path, file: &File, map: &str, id: i64, object: &str) -> Option<(Arc<Vec<Part>>, Vec<Slot>)> {
        let guid = part(map, "guid");
        if guid == Some(BUILT_IN) {
            return built_in(id).map(|m| (Arc::new(m), Vec::new()));
        }
        let from = match guid {
            None => path.to_path_buf(),
            Some(g) => self.index.get(g)?.clone(),
        };
        let lower = from.to_string_lossy().to_ascii_lowercase();
        if lower.ends_with(".fbx") || lower.ends_with(".obj") {
            let model = self.model(&from)?;
            return model.node(id, object).map(|n| (Arc::new(n.local.clone()), n.worn.clone()));
        }
        let key = (from.clone(), id);
        if let Some(m) = self.meshes.get(&key) {
            return m.clone().map(|m| (m, Vec::new()));
        }
        let mesh = match guid {
            None => inline_mesh(file, id),
            Some(_) => self.file(&from).and_then(|f| inline_mesh(&f, id)),
        }
        .map(Arc::new);
        self.meshes.insert(key, mesh.clone());
        mesh.map(|m| (m, Vec::new()))
    }
}

/// The scene or prefab's triangles, right-handed for the renderer. Reads the project's import
/// records the first time: call off the UI thread.
pub fn load(path: &Path) -> Option<Built> {
    let mut build = Build {
        index: index_of(path),
        files: HashMap::new(),
        models: HashMap::new(),
        meshes: HashMap::new(),
        out: Built { soup: Soup::new(), meshes: 0, missing: 0, partial: false },
    };
    let file = build.file(path)?;
    build.emit(path, &file, &Changes::new(), (IDENTITY, true), 0);
    let mut out = build.out;
    for (t, s) in out.soup.tris.iter_mut().zip(&mut out.soup.surf) {
        *t = mirror(*t);
        s.uv.swap(1, 2);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_as_xxhash64_does() {
        assert_eq!(xxh64(b""), 0xEF46DB3751D8E999);
        assert_eq!(xxh64(b"abc"), 0x44BC2CF5AD770999);
        assert_eq!(xxh64(b"Nobody inspects the spammish repetition"), 0xFBCEA83C8A378BF1);
    }

    #[test]
    fn places_built_in_shapes_through_parents() {
        let dir = std::env::temp_dir().join(format!("brysk-unity-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let object = |go: i64, tr: i64, mf: i64, father: i64, at: &str| {
            format!(
                "--- !u!1 &{go}\nGameObject:\n  m_Name: c\n  m_IsActive: 1\n--- !u!4 &{tr}\nTransform:\n  m_GameObject: {{fileID: {go}}}\n  m_LocalRotation: {{x: 0, y: 0, z: 0, w: 1}}\n  m_LocalPosition: {at}\n  m_LocalScale: {{x: 1, y: 1, z: 1}}\n  m_Father: {{fileID: {father}}}\n--- !u!33 &{mf}\nMeshFilter:\n  m_GameObject: {{fileID: {go}}}\n  m_Mesh: {{fileID: 10202, guid: {BUILT_IN}, type: 0}}\n"
            )
        };
        let text = format!("%YAML 1.1\n{}{}", object(1, 2, 3, 0, "{x: 0, y: 0, z: 0}"), object(4, 5, 6, 2, "{x: 3, y: 0, z: 0}"));
        let at = dir.join("two.prefab");
        std::fs::write(&at, text).unwrap();
        let built = load(&at).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!((built.meshes, built.missing, built.soup.tris.len()), (2, 0, 24));
        let xs: Vec<f32> = built.soup.tris.iter().flatten().map(|p| p[0]).collect();
        // (mirrored for the right-handed renderer)
        assert_eq!(xs.iter().copied().fold(f32::MAX, f32::min), -3.5);
        assert_eq!(xs.iter().copied().fold(f32::MIN, f32::max), 0.5);
    }
}
