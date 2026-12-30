//! 3D models for the canvas: reading FBX, OBJ, glTF and STL into triangles, and drawing them
//! on the CPU, lit and textured. Both run on background threads.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::paint::{Paint, Palette, Texture};
use crate::studio::{self, Set, Shadow, Studio};

pub type Tri = [[f32; 3]; 3];

/// A triangle's place on its picture, and which paint it wears.
#[derive(Clone, Copy, Default)]
pub struct Surf {
    pub uv: [[f32; 2]; 3],
    pub paint: u16,
}

/// Triangles as read, before they are fitted and smoothed.
pub struct Soup {
    pub tris: Vec<Tri>,
    pub surf: Vec<Surf>,
    pub paints: Palette,
}

impl Soup {
    pub fn new() -> Self {
        Self { tris: Vec::new(), surf: Vec::new(), paints: Palette::new() }
    }
}

pub struct Mesh {
    /// Centred on the origin, the farthest corner at distance 1.
    pub tris: Vec<Tri>,
    /// One for each triangle: the corners' normals, and their surface.
    normals: Vec<Tri>,
    surf: Vec<Surf>,
    paints: Vec<Paint>,
    pub info: Info,
    /// The lowest point, where the grid lies.
    pub floor: f32,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Info {
    pub meshes: usize,
    pub materials: usize,
    pub bones: usize,
    pub animations: usize,
    /// References a scene or prefab makes to meshes that could not be read.
    pub missing: usize,
    /// Only part of it fits.
    pub partial: bool,
    /// Width, height and depth in the file's own units.
    pub size: [f32; 3],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shading {
    /// Physically based, with every map the material has.
    Textured,
    Albedo,
    Roughness,
    Metallic,
    Occlusion,
    Emission,
    Solid,
    Wire,
    SolidWire,
    Normals,
    /// Faces turned away from the viewer in red: flipped normals show up.
    Facing,
}

#[derive(Clone, Copy, Debug)]
pub struct View {
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
    /// Shift of the picture, in units of its shorter side.
    pub pan: [f32; 2],
    pub shading: Shading,
    pub grid: bool,
    pub perspective: bool,
    pub studio: Studio,
    /// The aimed light: radians round from the viewer's line, and above level.
    pub light: [f32; 2],
    pub light_on: bool,
    pub shadows: bool,
}

impl Default for View {
    fn default() -> Self {
        Self { yaw: 0.6, pitch: 0.4, zoom: 1., pan: [0., 0.], shading: Shading::Textured, grid: false, perspective: false, studio: Studio::Plain, light: [-0.57, 0.6], light_on: true, shadows: false }
    }
}

/// What this file can draw; other 3D files only have the system's thumbnail.
pub fn can_draw(ext: &str) -> bool {
    matches!(ext.to_ascii_lowercase().as_str(), "fbx" | "obj" | "glb" | "gltf" | "stl" | "prefab")
}

const MAX_BYTES: u64 = 250 * 1024 * 1024;
const MAX_TRIS: usize = 3_000_000;

pub fn load(path: &Path) -> Option<Mesh> {
    if crate::file_viewer::cloud_only(path) {
        return None;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if matches!(ext.as_str(), "unity" | "prefab") {
        let built = crate::unity::load(path)?;
        let info = Info { meshes: built.meshes, missing: built.missing, partial: built.partial, materials: built.soup.paints.paints.len() - 1, ..Default::default() };
        return normalise(built.soup, info);
    }
    if std::fs::metadata(path).ok()?.len() > MAX_BYTES {
        return None;
    }
    let mut soup = Soup::new();
    let info = match ext.as_str() {
        "fbx" | "obj" => ufbx_soup(path, &mut soup)?,
        "glb" | "gltf" => gltf_soup(path, &mut soup)?,
        "stl" => {
            soup.tris = stl_tris(&std::fs::read(path).ok()?);
            soup.surf = vec![Surf::default(); soup.tris.len()];
            Info { meshes: 1, ..Default::default() }
        }
        _ => return None,
    };
    normalise(soup, info)
}

fn cross(t: &Tri) -> [f32; 3] {
    let e = |i: usize| [t[i][0] - t[0][0], t[i][1] - t[0][1], t[i][2] - t[0][2]];
    let (a, b) = (e(1), e(2));
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn unit(v: [f32; 3]) -> [f32; 3] {
    let l = v.iter().map(|c| c * c).sum::<f32>().sqrt().max(1e-20);
    v.map(|c| c / l)
}

/// Corner normals: faces meeting at a point are blended, unless they meet at a hard edge.
fn smooth(tris: &[Tri]) -> Vec<Tri> {
    let key = |p: [f32; 3]| p.map(|c| (c * 20000.).round() as i32);
    let mut around: HashMap<[i32; 3], [f32; 3]> = HashMap::with_capacity(tris.len());
    for t in tris {
        let n = cross(t);
        for p in t {
            let sum = around.entry(key(*p)).or_default();
            (0..3).for_each(|k| sum[k] += n[k]);
        }
    }
    tris.iter()
        .map(|t| {
            let face = unit(cross(t));
            t.map(|p| {
                let soft = unit(around[&key(p)]);
                if (0..3).map(|k| soft[k] * face[k]).sum::<f32>() > 0.75 { soft } else { face }
            })
        })
        .collect()
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// The directions in which u and v grow across a triangle.
fn tangents(t: &Tri, uv: &[[f32; 2]; 3]) -> ([f32; 3], [f32; 3]) {
    let e = |i: usize| [0, 1, 2].map(|k| t[i][k] - t[0][k]);
    let d = |i: usize| [uv[i][0] - uv[0][0], uv[i][1] - uv[0][1]];
    let (e1, e2, d1, d2) = (e(1), e(2), d(1), d(2));
    let sign = if d1[0] * d2[1] - d2[0] * d1[1] < 0. { -1. } else { 1. };
    (unit([0, 1, 2].map(|k| (e1[k] * d2[1] - e2[k] * d1[1]) * sign)), unit([0, 1, 2].map(|k| (e2[k] * d1[0] - e1[k] * d2[0]) * sign)))
}

/// One pixel of a material: physically based (GGX, two lamps and a sky), or one of its parts.
/// `towards` is the aimed light and `reach` how much of it arrives (none when off or shadowed).
fn surface(mode: Shading, paint: &Paint, uv: [f32; 2], n: [f32; 3], set: &Set, towards: [f32; 3], reach: f32) -> [u8; 3] {
    let byte = |c: [f32; 3]| c.map(|c| (c * 255.).clamp(0., 255.) as u8);
    if mode == Shading::Normals {
        return byte(n.map(|c| c * 0.5 + 0.5));
    }
    let read = |map: &crate::paint::Map| map.as_ref().map(|(t, channel)| t.at(uv[0], uv[1])[*channel]);
    let texel = paint.texture.as_ref().map_or([1.; 4], |t| t.at(uv[0], uv[1]));
    let base = [0, 1, 2].map(|k| texel[k] * paint.color[k]);
    let metal = (read(&paint.metal).map_or(paint.metallic, |v| v * if paint.smooth_map { 1. } else { paint.metallic })).clamp(0., 1.);
    let rough = match read(&paint.rough) {
        Some(v) if paint.smooth_map => 1. - v * paint.smoothness,
        Some(v) => v * paint.roughness,
        None => paint.roughness,
    }
    .clamp(0.05, 1.);
    let ao = read(&paint.occlusion).unwrap_or(1.);
    let glow = paint.glow.as_ref().map_or([1.; 4], |t| t.at(uv[0], uv[1]));
    let glow = [0, 1, 2].map(|k| glow[k] * paint.glow_color[k]);
    match mode {
        Shading::Albedo => return byte(base),
        Shading::Roughness => return byte([rough; 3]),
        Shading::Metallic => return byte([metal; 3]),
        Shading::Occlusion => return byte([ao; 3]),
        Shading::Emission => return byte(glow),
        _ => {}
    }
    // (colours are stored for the eye: light adds up in linear terms)
    let albedo = base.map(|c| c * c);
    let f0 = albedo.map(|c| 0.04 + (c - 0.04) * metal);
    let diffuse = albedo.map(|c| c * (1. - metal));
    let ndv = n[2].max(1e-3);
    let fresnel = |f0: f32, cos: f32, top: f32| f0 + (top.max(f0) - f0) * (1. - cos).clamp(0., 1.).powi(5);
    // the surroundings: sky over ground, with a bright band for metals to catch
    let around = |y: f32| {
        let t = ((y + 0.35) * 1.2).clamp(0., 1.);
        [0, 1, 2].map(|k| set.ground[k] + (set.sky[k] - set.ground[k]) * t)
    };
    let reflected = [2. * n[2] * n[0], 2. * n[2] * n[1], 2. * n[2] * n[2] - 1.];
    let band = (1. - ((reflected[1] - 0.35).abs() * 3.5)).max(0.) * (1. - rough);
    let irradiance = around(n[1] * 0.6);
    let seen = around(reflected[1]);
    let mirrored = [0, 1, 2].map(|k| (seen[k] + set.strip[k] * band) * (1. - rough) + irradiance[k] * rough);
    let mut out = [0, 1, 2].map(|k| (diffuse[k] * irradiance[k] + mirrored[k] * fresnel(f0[k], ndv, 1. - rough)) * ao);
    let a2 = (rough * rough).powi(2);
    let lamps = [(towards, set.key.map(|c| c * reach)), (unit(set.fill.0), set.fill.1)];
    for (light, power) in lamps {
        let ndl = dot(n, light).max(0.);
        if ndl <= 0. {
            continue;
        }
        let half = unit([light[0], light[1], light[2] + 1.]);
        let ndh = dot(n, half).max(0.);
        let lh = dot(light, half).max(0.1);
        let d = ndh * ndh * (a2 - 1.) + 1.;
        let spec = a2 / (d * d) * 0.25 / (lh * lh * (rough + 0.5));
        for k in 0..3 {
            out[k] += (diffuse[k] + spec.min(40.) * fresnel(f0[k], lh, 1.)) * ndl * power[k];
        }
    }
    // bright parts roll off instead of clipping, then back to stored colours
    byte([0, 1, 2].map(|k| {
        let c = out[k] + glow[k] * glow[k];
        let c = if c > 0.7 { 0.7 + (c - 0.7) / (1. + (c - 0.7) * 3.3) } else { c };
        c.sqrt()
    }))
}

fn normalise(soup: Soup, mut info: Info) -> Option<Mesh> {
    let Soup { mut tris, mut surf, paints } = soup;
    surf.resize(tris.len(), Surf::default());
    let finite: Vec<bool> = tris.iter().map(|t| t.iter().flatten().all(|v| v.is_finite())).collect();
    let mut keep = finite.iter();
    surf.retain(|_| *keep.next().unwrap_or(&false));
    let mut keep = finite.iter();
    tris.retain(|_| *keep.next().unwrap_or(&false));
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in tris.iter().flatten() {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let mid = [0, 1, 2].map(|k| (lo[k] + hi[k]) / 2.);
    let far = tris.iter().flatten().map(|p| (0..3).map(|k| (p[k] - mid[k]).powi(2)).sum::<f32>()).fold(0f32, f32::max).sqrt();
    if tris.is_empty() || far <= 0. {
        return None;
    }
    for p in tris.iter_mut().flatten() {
        for k in 0..3 {
            p[k] = (p[k] - mid[k]) / far;
        }
    }
    info.size = [0, 1, 2].map(|k| hi[k] - lo[k]);
    let normals = smooth(&tris);
    Some(Mesh { tris, normals, surf, paints: paints.paints, info, floor: (lo[1] - mid[1]) / far })
}

/// A model's picture, wherever it has ended up: where the file says, or beside the model.
fn beside(model: &Path, named: &str) -> Option<PathBuf> {
    let named = named.replace('\\', "/");
    if named.is_empty() {
        return None;
    }
    let dir = model.parent()?;
    let file = Path::new(&named).file_name()?;
    let mut places = vec![dir.join(&named), PathBuf::from(&named), dir.join(file)];
    for from in [Some(dir), dir.parent()].into_iter().flatten() {
        places.extend(["textures", "Textures"].map(|t| from.join(t).join(file)));
    }
    places.into_iter().find(|p| p.is_file())
}

/// The paint of a material as the model file itself describes it.
pub fn file_paint(material: &ufbx::Material, model: &Path, paints: &mut Palette) -> u16 {
    let key = format!("{}#{}", model.display(), material.element.element_id);
    paints.paint(&key, |paints| {
        let mut read = |t: &Option<ufbx::Ref<ufbx::Texture>>| {
            t.as_ref().and_then(|t| {
                if t.content.len() > 0 {
                    Texture::read(&t.content, Some(Path::new(&*t.filename))).map(std::sync::Arc::new)
                } else {
                    [&t.relative_filename, &t.filename, &t.absolute_filename].into_iter().find_map(|n| beside(model, n)).and_then(|p| paints.picture(&p))
                }
            })
        };
        let (pbr, old) = (&material.pbr, &material.fbx);
        let map = if pbr.base_color.has_value || pbr.base_color.texture.is_some() { &pbr.base_color } else { &old.diffuse_color };
        let texture = read(&map.texture);
        let c = map.value_vec4;
        // (a picture usually replaces the colour, which exporters leave black or grey)
        let color = if texture.is_some() { [1.; 3] } else if map.has_value { [c.x as f32, c.y as f32, c.z as f32] } else { Paint::default().color };
        let mut out = Paint { color, texture, ..Default::default() };
        out.normal = read(&pbr.normal_map.texture).or_else(|| read(&old.normal_map.texture));
        out.metal = read(&pbr.metalness.texture).map(|t| (t, 0));
        out.metallic = if out.metal.is_some() { 1. } else if pbr.metalness.has_value { pbr.metalness.value_vec4.x as f32 } else { 0. };
        out.rough = read(&pbr.roughness.texture).map(|t| (t, 0));
        if out.rough.is_some() {
            out.roughness = 1.;
        } else if pbr.roughness.has_value {
            out.roughness = pbr.roughness.value_vec4.x as f32;
        }
        out.occlusion = read(&pbr.ambient_occlusion.texture).map(|t| (t, 0));
        out.glow = read(&pbr.emission_color.texture);
        let e = pbr.emission_color.value_vec4;
        let strength = if pbr.emission_factor.has_value { pbr.emission_factor.value_vec4.x as f32 } else { 1. };
        out.glow_color = if out.glow.is_some() { [1.; 3] } else if pbr.emission_color.has_value { [e.x as f32, e.y as f32, e.z as f32].map(|c| c * strength) } else { [0.; 3] };
        Some(out)
    })
}

fn ufbx_soup(path: &Path, soup: &mut Soup) -> Option<Info> {
    let opts = ufbx::LoadOpts { target_axes: ufbx::CoordinateAxes::right_handed_y_up(), load_external_files: true, ignore_missing_external_files: true, ..Default::default() };
    let scene = ufbx::load_file(path.to_str()?, opts).ok()?;
    let info = Info { meshes: scene.meshes.len(), materials: scene.materials.len(), bones: scene.bones.len(), animations: scene.anim_stacks.len(), ..Default::default() };
    for node in &scene.nodes {
        let Some(mesh) = &node.mesh else { continue };
        let materials = if node.materials.len() > 0 { &node.materials } else { &mesh.materials };
        let worn: Vec<u16> = materials
            .iter()
            .map(|m| crate::unity::material_beside(path, &m.element.name, &mut soup.paints).unwrap_or_else(|| file_paint(m, path, &mut soup.paints)))
            .collect();
        for (n, face) in mesh.faces.iter().enumerate() {
            let paint = mesh.face_material.get(n).and_then(|&m| worn.get(m as usize)).copied().unwrap_or(0);
            let at = |i: u32| {
                let p = ufbx::transform_position(&node.geometry_to_world, mesh.vertex_position[i as usize]);
                [p.x as f32, p.y as f32, p.z as f32]
            };
            let uv = |i: u32| {
                if !mesh.vertex_uv.exists {
                    return [0., 0.];
                }
                let t = mesh.vertex_uv[i as usize];
                [t.x as f32, t.y as f32]
            };
            for i in 1..face.num_indices.saturating_sub(1) {
                let corners = [face.index_begin, face.index_begin + i, face.index_begin + i + 1];
                soup.tris.push(corners.map(at));
                soup.surf.push(Surf { uv: corners.map(uv), paint });
            }
            if soup.tris.len() >= MAX_TRIS {
                return Some(info);
            }
        }
    }
    Some(info)
}

fn gltf_soup(path: &Path, soup: &mut Soup) -> Option<Info> {
    let gltf::Gltf { document, blob } = gltf::Gltf::open(path).ok()?;
    let dir = path.parent()?;
    let info = Info {
        meshes: document.meshes().count(),
        materials: document.materials().count(),
        bones: document.skins().map(|s| s.joints().count()).sum(),
        animations: document.animations().count(),
        ..Default::default()
    };
    let buffers: Vec<Vec<u8>> = document
        .buffers()
        .map(|b| match b.source() {
            gltf::buffer::Source::Bin => blob.clone().unwrap_or_default(),
            // (a data: URI reads as a missing file and the model has no drawing)
            gltf::buffer::Source::Uri(uri) => {
                    let file = dir.join(uri.replace("%20", " "));
                    if crate::file_viewer::cloud_only(&file) { Vec::new() } else { std::fs::read(file).unwrap_or_default() }
                },
        })
        .collect();
    let identity = [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.], [0., 0., 0., 1.]];
    let mut stack: Vec<(gltf::Node, [[f32; 4]; 4])> = document.scenes().flat_map(|s| s.nodes()).map(|n| (n, identity)).collect();
    while let Some((node, parent)) = stack.pop() {
        // column-major: m[column][row]
        let local = node.transform().matrix();
        let m: [[f32; 4]; 4] = std::array::from_fn(|c| std::array::from_fn(|r| (0..4).map(|k| parent[k][r] * local[c][k]).sum()));
        stack.extend(node.children().map(|c| (c, m)));
        let Some(mesh) = node.mesh() else { continue };
        for prim in mesh.primitives() {
            if prim.mode() != gltf::mesh::Mode::Triangles {
                continue;
            }
            // (an accessor pointing past its buffer would panic in the reader)
            let fits = |a: gltf::Accessor| {
                a.view().is_some_and(|v| buffers.get(v.buffer().index()).is_some_and(|b| v.offset() + v.length() <= b.len()) && a.offset() + a.count().saturating_sub(1) * v.stride().unwrap_or(a.size()) + a.size() <= v.length())
            };
            if !prim.get(&gltf::Semantic::Positions).is_some_and(fits) || prim.indices().is_some_and(|a| !fits(a)) {
                continue;
            }
            let material = prim.material();
            let paint = soup.paints.paint(&format!("gltf{:?}", material.index()), |paints| {
                let pbr = material.pbr_metallic_roughness();
                let c = pbr.base_color_factor();
                let mut read = |t: gltf::Texture| match t.source().source() {
                    gltf::image::Source::Uri { uri, .. } => paints.picture(&dir.join(uri.replace("%20", " "))),
                    gltf::image::Source::View { view, .. } => buffers.get(view.buffer().index())?.get(view.offset()..view.offset() + view.length()).and_then(|d| Texture::read(d, None)).map(std::sync::Arc::new),
                };
                let texture = pbr.base_color_texture().and_then(|t| read(t.texture()));
                let mut out = Paint { color: [c[0], c[1], c[2]], texture, metallic: pbr.metallic_factor(), roughness: pbr.roughness_factor(), ..Default::default() };
                if let Some(t) = pbr.metallic_roughness_texture().and_then(|t| read(t.texture())) {
                    out.rough = Some((t.clone(), 1));
                    out.metal = Some((t, 2));
                }
                if let Some(n) = material.normal_texture() {
                    out.normal_scale = n.scale();
                    out.normal = read(n.texture());
                }
                out.occlusion = material.occlusion_texture().and_then(|t| read(t.texture())).map(|t| (t, 0));
                out.glow = material.emissive_texture().and_then(|t| read(t.texture()));
                out.glow_color = material.emissive_factor();
                Some(out)
            });
            let reader = prim.reader(|b| buffers.get(b.index()).map(Vec::as_slice));
            let Some(positions) = reader.read_positions() else { continue };
            let points: Vec<[f32; 3]> = positions.map(|p| [0, 1, 2].map(|r| m[0][r] * p[0] + m[1][r] * p[1] + m[2][r] * p[2] + m[3][r])).collect();
            let coords_fit = prim.get(&gltf::Semantic::TexCoords(0)).is_some_and(fits);
            // (glTF counts v downwards)
            let coords: Vec<[f32; 2]> = coords_fit.then(|| reader.read_tex_coords(0)).flatten().map(|t| t.into_f32().map(|[u, v]| [u, 1. - v]).collect()).unwrap_or_default();
            let order: Vec<u32> = match reader.read_indices() {
                Some(i) => i.into_u32().collect(),
                None => (0..points.len() as u32).collect(),
            };
            for t in order.chunks_exact(3) {
                if let (Some(&a), Some(&b), Some(&c)) = (points.get(t[0] as usize), points.get(t[1] as usize), points.get(t[2] as usize)) {
                    soup.tris.push([a, b, c]);
                    soup.surf.push(Surf { uv: [0, 1, 2].map(|k| coords.get(t[k] as usize).copied().unwrap_or_default()), paint });
                }
            }
            if soup.tris.len() >= MAX_TRIS {
                return Some(info);
            }
        }
    }
    Some(info)
}

/// Binary or text STL. STL is Z-up by habit; it is stood upright here.
fn stl_tris(data: &[u8]) -> Vec<Tri> {
    let up = |p: [f32; 3]| [p[0], p[2], -p[1]];
    let count = data.get(80..84).map(|b| u32::from_le_bytes(b.try_into().expect("four bytes")) as usize);
    if let Some(n) = count
        && data.len() == 84 + n.saturating_mul(50)
    {
        return data[84..]
            .chunks_exact(50)
            .take(MAX_TRIS)
            .map(|c| {
                let f = |i: usize| f32::from_le_bytes(c[i..i + 4].try_into().expect("four bytes"));
                [12, 24, 36].map(|o| up([f(o), f(o + 4), f(o + 8)]))
            })
            .collect();
    }
    let text = String::from_utf8_lossy(data);
    let points: Vec<[f32; 3]> = text
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            (w.next()? == "vertex").then_some(())?;
            let mut n = || w.next()?.parse::<f32>().ok();
            Some(up([n()?, n()?, n()?]))
        })
        .take(MAX_TRIS * 3)
        .collect();
    points.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect()
}

struct Frame {
    w: usize,
    h: usize,
    pixels: Vec<u8>,
    depth: Vec<f32>,
}

impl Frame {
    fn put(&mut self, at: usize, z: f32, rgb: [u8; 3]) {
        if z > self.depth[at] {
            self.depth[at] = z;
            // (BGRA)
            self.pixels[at * 4..at * 4 + 4].copy_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
        }
    }

    /// Fills the triangle; `ink` is given each pixel's weights of the three corners.
    fn triangle(&mut self, v: &[[f32; 3]; 3], ink: impl Fn(f32, f32, f32) -> [u8; 3]) {
        let area = (v[1][0] - v[0][0]) * (v[2][1] - v[0][1]) - (v[2][0] - v[0][0]) * (v[1][1] - v[0][1]);
        if area.abs() < 1e-6 {
            return;
        }
        let range = |k: usize, max: usize| {
            let a = [v[0][k], v[1][k], v[2][k]];
            let lo = a[0].min(a[1]).min(a[2]).floor().max(0.) as usize;
            let hi = a[0].max(a[1]).max(a[2]).ceil().min(max as f32 - 1.);
            (lo, if hi < 0. { None } else { Some(hi as usize) })
        };
        let ((x0, Some(x1)), (y0, Some(y1))) = (range(0, self.w), range(1, self.h)) else { return };
        for py in y0..=y1 {
            for px in x0..=x1 {
                let (x, y) = (px as f32 + 0.5, py as f32 + 0.5);
                let w = |i: usize, j: usize| ((v[j][0] - v[i][0]) * (y - v[i][1]) - (v[j][1] - v[i][1]) * (x - v[i][0])) / area;
                let (w2, w0, w1) = (w(0, 1), w(1, 2), w(2, 0));
                if w0 >= 0. && w1 >= 0. && w2 >= 0. {
                    let (at, z) = (py * self.w + px, w0 * v[0][2] + w1 * v[1][2] + w2 * v[2][2]);
                    if z > self.depth[at] {
                        self.put(at, z, ink(w0, w1, w2));
                    }
                }
            }
        }
    }

    /// The ground under a model: `ink` gives (how solid it is, how shadowed). With a colour it
    /// is painted; without, only its shadow darkens what is behind.
    fn floor(&mut self, v: &[[f32; 3]; 3], ink: impl Fn(f32, f32, f32) -> (f32, f32), color: Option<[f32; 3]>) {
        let area = (v[1][0] - v[0][0]) * (v[2][1] - v[0][1]) - (v[2][0] - v[0][0]) * (v[1][1] - v[0][1]);
        if area.abs() < 1e-6 {
            return;
        }
        let range = |k: usize, max: usize| {
            let lo = v[0][k].min(v[1][k]).min(v[2][k]).floor().max(0.) as usize;
            let hi = v[0][k].max(v[1][k]).max(v[2][k]).ceil().clamp(0., max as f32 - 1.) as usize;
            lo..=hi
        };
        for py in range(1, self.h) {
            for px in range(0, self.w) {
                let (x, y) = (px as f32 + 0.5, py as f32 + 0.5);
                let w = |i: usize, j: usize| ((v[j][0] - v[i][0]) * (y - v[i][1]) - (v[j][1] - v[i][1]) * (x - v[i][0])) / area;
                let (w2, w0, w1) = (w(0, 1), w(1, 2), w(2, 0));
                if !(w0 >= 0. && w1 >= 0. && w2 >= 0.) {
                    continue;
                }
                let (fade, shade) = ink(w0, w1, w2);
                let pixel = &mut self.pixels[(py * self.w + px) * 4..][..4];
                match color {
                    Some(c) => {
                        let dim = 1. - 0.55 * shade;
                        for k in 0..3 {
                            let floor = c[2 - k] * dim * 255.;
                            pixel[k] = (f32::from(pixel[k]) * (1. - fade) + floor * fade) as u8;
                        }
                    }
                    None => pixel.copy_from_slice(&[0, 0, 0, (150. * fade * shade) as u8]),
                }
            }
        }
    }

    fn line(&mut self, a: [f32; 3], b: [f32; 3], rgb: [u8; 3]) {
        let steps = (b[0] - a[0]).abs().max((b[1] - a[1]).abs()).ceil().clamp(1., 8192.);
        for i in 0..=steps as usize {
            let t = i as f32 / steps;
            let [x, y, z] = [0, 1, 2].map(|k| a[k] + (b[k] - a[k]) * t);
            if x >= 0. && y >= 0. && (x as usize) < self.w && (y as usize) < self.h {
                // (a little towards the viewer, so an edge wins over its own face)
                self.put(y as usize * self.w + x as usize, z + 0.004, rgb);
            }
        }
    }
}

/// The model as `view` sees it, `w` by `h` pixels, as BGRA with a clear background.
pub fn render(mesh: &Mesh, view: &View, w: u32, h: u32) -> Vec<u8> {
    let mut f = Frame { w: w as usize, h: h as usize, pixels: vec![0; (w * h * 4) as usize], depth: vec![f32::MIN; (w * h) as usize] };
    let (sy, cy) = view.yaw.sin_cos();
    let (sp, cp) = view.pitch.sin_cos();
    let short = w.min(h) as f32;
    let scale = short * 0.47 * view.zoom;
    let mid = [w as f32 / 2. + view.pan[0] * short, h as f32 / 2. + view.pan[1] * short];
    let turn = |[x, y, z]: [f32; 3]| {
        let (x, z) = (x * cy + z * sy, z * cy - x * sy);
        [x, y * cp - z * sp, y * sp + z * cp]
    };
    let screen = |[x, y, z]: [f32; 3]| {
        let near = if view.perspective { 3. / (3. - z).max(0.2) } else { 1. };
        [mid[0] + x * scale * near, mid[1] - y * scale * near, z]
    };
    let set = view.studio.set();
    if let Some((top, bottom)) = set.backdrop {
        for (y, row) in f.pixels.chunks_exact_mut(f.w * 4).enumerate() {
            let t = y as f32 / f.h.max(1) as f32;
            let c = [0, 1, 2].map(|k| ((top[k] + (bottom[k] - top[k]) * t) * 255.) as u8);
            for p in row.chunks_exact_mut(4) {
                p.copy_from_slice(&[c[2], c[1], c[0], 255]);
            }
        }
    }
    // the aimed light is fixed to the viewer; the shadow is worked out in the model's space
    let towards = studio::towards(view.light[0], view.light[1]);
    let back = |[x, y, z]: [f32; 3]| {
        let (y, z) = (y * cp + z * sp, z * cp - y * sp);
        [x * cy - z * sy, y, x * sy + z * cy]
    };
    let shadow = (view.shadows && view.light_on && view.shading != Shading::Wire).then(|| Shadow::cast(&mesh.tris, back(towards)));
    // a floor to catch the shadow (only from above)
    if let Some(shadow) = shadow.as_ref().filter(|_| view.pitch > 0.02) {
        let (y, r) = (mesh.floor - 0.004, 1.6f32);
        let corners = [[-r, y, -r], [r, y, -r], [r, y, r], [-r, y, r]];
        for t in [[0, 1, 2], [0, 2, 3]] {
            let world = t.map(|i| corners[i]);
            let turned = world.map(turn);
            let v = turned.map(screen);
            let near = turned.map(|p| if view.perspective { 3. / (3. - p[2]).max(0.2) } else { 1. });
            f.floor(&v, |a, b, c| {
                let (a, b, c) = (a * near[0], b * near[1], c * near[2]);
                let sum = a + b + c;
                let p = [0, 1, 2].map(|k| (a * world[0][k] + b * world[1][k] + c * world[2][k]) / sum);
                let fade = (1.6 - (p[0] * p[0] + p[2] * p[2]).sqrt() * 1.25).clamp(0., 1.);
                let shade = 1. - shadow.lit(p, 0.);
                (fade, shade)
            }, set.backdrop.map(|_| set.floor));
        }
    }
    if view.grid {
        let y = mesh.floor;
        for i in -4..=4 {
            let at = i as f32 * 0.25;
            let axis = i == 0;
            f.line(screen(turn([at, y, -1.])), screen(turn([at, y, 1.])), if axis { [80, 140, 255] } else { [90, 90, 96] });
            f.line(screen(turn([-1., y, at])), screen(turn([1., y, at])), if axis { [235, 80, 80] } else { [90, 90, 96] });
        }
        f.line(screen(turn([0., y, 0.])), screen(turn([0., y + 1., 0.])), [90, 200, 90]);
    }
    for ((t, corner), surf) in mesh.tris.iter().zip(&mesh.normals).zip(&mesh.surf) {
        let r = t.map(turn);
        let v = r.map(screen);
        let n = unit(cross(&r));
        let away = n[2] < 0.;
        let flip = if away { -1. } else { 1. };
        // the aimed light, a weak one from the right, the sky above
        let light = |n: [f32; 3]| {
            let n = n.map(|c| c * flip);
            let key = if view.light_on { dot(n, towards).max(0.) } else { 0. };
            let fill = (0.8 * n[0] + 0.1 * n[1] + 0.3 * n[2]).max(0.);
            0.32 + 0.14 * n[1] + 0.62 * key + 0.14 * fill
        };
        let normals = corner.map(turn);
        let lit = normals.map(light);
        let at = |a: f32, b: f32, c: f32| a * lit[0] + b * lit[1] + c * lit[2];
        let tint = |base: [f32; 3], l: f32| base.map(|c| (c * l * 255.).clamp(0., 255.) as u8);
        match view.shading {
            Shading::Solid => f.triangle(&v, |a, b, c| tint([0.72, 0.75, 0.79], at(a, b, c))),
            Shading::SolidWire => f.triangle(&v, |a, b, c| tint([0.68, 0.71, 0.75], at(a, b, c))),
            Shading::Facing => f.triangle(&v, |a, b, c| {
                let l = at(a, b, c);
                tint(if away { [0.85, 0.18, 0.18] } else { [0.26, 0.5, 0.85] }, l)
            }),
            Shading::Wire => {}
            mode => {
                let paint = &mesh.paints[usize::from(surf.paint).min(mesh.paints.len() - 1)];
                // (perspective: a corner's share is weighed by how near it is)
                let near = r.map(|p| if view.perspective { 3. / (3. - p[2]).max(0.2) } else { 1. });
                let (tangent, bitangent) = tangents(&r, &surf.uv);
                f.triangle(&v, |a, b, c| {
                    let (a2, b2, c2) = (a * near[0], b * near[1], c * near[2]);
                    let sum = a2 + b2 + c2;
                    let uv = [0, 1].map(|k| (a2 * surf.uv[0][k] + b2 * surf.uv[1][k] + c2 * surf.uv[2][k]) / sum * paint.scale[k] + paint.offset[k]);
                    let mut n = unit([0, 1, 2].map(|k| (a * normals[0][k] + b * normals[1][k] + c * normals[2][k]) * flip));
                    if let Some(map) = &paint.normal {
                        let t = map.at(uv[0], uv[1]);
                        let (x, y, z) = ((t[0] * 2. - 1.) * paint.normal_scale, (t[1] * 2. - 1.) * paint.normal_scale, (t[2] * 2. - 1.).max(0.05));
                        let across = |v: [f32; 3]| unit([0, 1, 2].map(|k| v[k] - n[k] * dot(n, v)));
                        let (tx, ty) = (across(tangent), across(bitangent));
                        n = unit([0, 1, 2].map(|k| tx[k] * x + ty[k] * y + n[k] * z));
                    }
                    let reach = match &shadow {
                        _ if !view.light_on => 0.,
                        Some(s) => {
                            let p = [0, 1, 2].map(|k| (a2 * t[0][k] + b2 * t[1][k] + c2 * t[2][k]) / sum);
                            s.lit(p, 1. - dot(n, towards).clamp(0., 1.))
                        }
                        None => 1.,
                    };
                    surface(mode, paint, uv, n, &set, towards, reach)
                });
            }
        }
        if matches!(view.shading, Shading::Wire | Shading::SolidWire) {
            let ink = if view.shading == Shading::Wire { [150, 200, 255] } else { [30, 34, 40] };
            for (i, j) in [(0, 1), (1, 2), (2, 0)] {
                f.line(v[i], v[j], ink);
            }
        }
    }
    f.pixels
}

#[cfg(test)]
mod tests {
    use super::{Shading, View, load, render};

    #[test]
    fn stl_and_obj_load_and_draw() {
        let dir = std::env::temp_dir().join(format!("brysk-models-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("t.stl"), "solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 0 1\nendloop\nendfacet\nendsolid t\n").unwrap();
        std::fs::write(dir.join("q.obj"), "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf 1 2 3 4\n").unwrap();
        std::fs::write(dir.join("bad.glb"), "not a model").unwrap();
        for (name, tris) in [("t.stl", 1), ("q.obj", 2)] {
            let mesh = load(&dir.join(name)).unwrap();
            assert_eq!(mesh.tris.len(), tris, "{name}");
            let view = View { yaw: 0., pitch: 0., ..Default::default() };
            let pixels = render(&mesh, &view, 64, 64);
            assert_eq!(pixels[(32 * 64 + 32) * 4 + 3], 255, "{name} covers the middle");
            assert_eq!(pixels[3], 0, "{name} leaves the corner clear");
            for shading in [Shading::Wire, Shading::SolidWire, Shading::Normals, Shading::Facing] {
                let p = render(&mesh, &View { shading, grid: true, perspective: true, zoom: 6., ..view }, 40, 24);
                assert!(p.iter().any(|&b| b != 0), "{name} {shading:?} draws something");
            }
        }
        assert!(load(&dir.join("bad.glb")).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
