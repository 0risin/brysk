//! Where a model stands to be looked at: backdrops with their own lamps and surroundings, a key
//! light that can be aimed, and the shadows it casts.

use crate::models::Tri;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Studio {
    /// The window's own grey shows behind.
    #[default]
    Plain,
    Softbox,
    Sunset,
    Night,
    Daylight,
}

type Rgb = [f32; 3];

pub struct Set {
    /// Top and bottom of the backdrop.
    pub backdrop: Option<(Rgb, Rgb)>,
    pub floor: Rgb,
    /// What is seen (and reflected) above and below, and a bright strip for shiny things.
    pub sky: Rgb,
    pub ground: Rgb,
    pub strip: Rgb,
    /// The aimed light, and a second one that stays put (direction towards it, in view space).
    pub key: Rgb,
    pub fill: ([f32; 3], Rgb),
}

impl Studio {
    pub fn set(self) -> Set {
        match self {
            Studio::Plain => Set { backdrop: None, floor: [0.; 3], sky: [0.71; 3], ground: [0.16; 3], strip: [0.9; 3], key: [1.05; 3], fill: ([0.91, 0.11, 0.34], [0.35; 3]) },
            Studio::Softbox => Set {
                backdrop: Some(([0.78, 0.79, 0.81], [0.55, 0.56, 0.58])),
                floor: [0.60, 0.61, 0.63],
                sky: [0.90, 0.91, 0.93],
                ground: [0.34, 0.34, 0.35],
                strip: [1.0; 3],
                key: [0.95, 0.93, 0.90],
                fill: ([0.91, 0.11, 0.34], [0.34, 0.36, 0.40]),
            },
            Studio::Sunset => Set {
                backdrop: Some(([0.24, 0.16, 0.30], [0.80, 0.42, 0.24])),
                floor: [0.34, 0.21, 0.19],
                sky: [0.55, 0.38, 0.52],
                ground: [0.30, 0.16, 0.11],
                strip: [1.0, 0.55, 0.25],
                key: [1.45, 0.82, 0.45],
                fill: ([0.85, 0.1, -0.5], [0.35, 0.30, 0.65]),
            },
            Studio::Night => Set {
                backdrop: Some(([0.015, 0.02, 0.05], [0.07, 0.09, 0.15])),
                floor: [0.06, 0.07, 0.11],
                sky: [0.14, 0.18, 0.32],
                ground: [0.03, 0.035, 0.05],
                strip: [0.35, 0.65, 1.0],
                key: [0.45, 0.60, 1.0],
                fill: ([0.8, 0.0, -0.6], [0.55, 0.20, 0.50]),
            },
            Studio::Daylight => Set {
                backdrop: Some(([0.36, 0.58, 0.86], [0.78, 0.85, 0.92])),
                floor: [0.45, 0.43, 0.38],
                sky: [0.55, 0.68, 0.92],
                ground: [0.33, 0.28, 0.21],
                strip: [1.0, 0.98, 0.92],
                key: [1.55, 1.45, 1.28],
                fill: ([-0.2, -0.9, 0.3], [0.12, 0.10, 0.07]),
            },
        }
    }
}

/// The direction towards a light `around` radians from the viewer's line and `up` above level.
pub fn towards(around: f32, up: f32) -> [f32; 3] {
    [around.sin() * up.cos(), up.sin(), around.cos() * up.cos()]
}

const SIDE: usize = 768;

/// What the light sees: how close to it the model comes at each place.
pub struct Shadow {
    light: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    /// Half the width of what is covered.
    reach: f32,
    depth: Vec<f32>,
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn unit(v: [f32; 3]) -> [f32; 3] {
    let l = dot(v, v).sqrt().max(1e-9);
    v.map(|c| c / l)
}

impl Shadow {
    /// `light` points towards the light, in the model's own space.
    pub fn cast(tris: &[Tri], light: [f32; 3]) -> Self {
        let light = unit(light);
        let aside = if light[1].abs() > 0.95 { [1., 0., 0.] } else { [0., 1., 0.] };
        let right = unit(cross(aside, light));
        let up = cross(light, right);
        let mut s = Self { light, right, up, reach: 1.02, depth: vec![f32::MIN; SIDE * SIDE] };
        for t in tris {
            let v = t.map(|p| s.place(p));
            let area = (v[1][0] - v[0][0]) * (v[2][1] - v[0][1]) - (v[2][0] - v[0][0]) * (v[1][1] - v[0][1]);
            if area.abs() < 1e-7 {
                continue;
            }
            let range = |k: usize| {
                let lo = v[0][k].min(v[1][k]).min(v[2][k]).floor().max(0.) as usize;
                let hi = v[0][k].max(v[1][k]).max(v[2][k]).ceil().clamp(0., SIDE as f32 - 1.) as usize;
                lo..=hi
            };
            for y in range(1) {
                for x in range(0) {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let w = |i: usize, j: usize| ((v[j][0] - v[i][0]) * (py - v[i][1]) - (v[j][1] - v[i][1]) * (px - v[i][0])) / area;
                    let (w2, w0, w1) = (w(0, 1), w(1, 2), w(2, 0));
                    if w0 >= 0. && w1 >= 0. && w2 >= 0. {
                        let z = w0 * v[0][2] + w1 * v[1][2] + w2 * v[2][2];
                        let at = y * SIDE + x;
                        s.depth[at] = s.depth[at].max(z);
                    }
                }
            }
        }
        s
    }

    fn place(&self, p: [f32; 3]) -> [f32; 3] {
        let to = SIDE as f32 / (2. * self.reach);
        [(dot(p, self.right) + self.reach) * to, (dot(p, self.up) + self.reach) * to, dot(p, self.light)]
    }

    /// How much of the light reaches `p`, 0 to 1. `slant` is how edge-on the surface is to the
    /// light (0 facing it): such surfaces need more slack not to shade themselves.
    pub fn lit(&self, p: [f32; 3], slant: f32) -> f32 {
        let [x, y, z] = self.place(p);
        let bias = 0.006 + 0.02 * slant;
        let mut seen = 0.;
        for (dx, dy) in [(-0.8f32, -0.8f32), (0.8, -0.8), (-0.8, 0.8), (0.8, 0.8)] {
            let (x, y) = (x + dx, y + dy);
            let blocked = x >= 0. && y >= 0. && (x as usize) < SIDE && (y as usize) < SIDE && self.depth[y as usize * SIDE + x as usize] > z + bias;
            seen += if blocked { 0. } else { 0.25 };
        }
        seen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plate_shades_what_is_under_it() {
        let plate = [[[-0.3, 0.5, -0.3], [0.3, 0.5, -0.3], [0.3, 0.5, 0.3]], [[-0.3, 0.5, -0.3], [0.3, 0.5, 0.3], [-0.3, 0.5, 0.3]]];
        let s = Shadow::cast(&plate, [0., 1., 0.]);
        assert_eq!(s.lit([0., -0.5, 0.], 0.), 0.);
        assert_eq!(s.lit([0.7, -0.5, 0.], 0.), 1.);
        // the plate itself is in the light
        assert_eq!(s.lit([0., 0.5, 0.], 0.), 1.);
    }
}
