//! Live tiles, on the canvas and in the folder grid: 3D models are drawn, text files show their
//! first lines, and films move. At rest a tile keeps its whole thumbnail and shows a small
//! picture-in-picture that fades through moments of the film. Under the pointer the tile is the
//! film itself: moving left and right scrubs, holding still plays from there, silently.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use crate::audio::{self, Wave};
use crate::models::{self, Mesh};
use rf_player::{Media, NullSink, Player};

/// The moments of a film shown at rest.
const MOMENTS: [f64; 4] = [0.12, 0.37, 0.62, 0.87];
const PEEK_WIDTH: u32 = 256;
const CLIPS_MAX: usize = 150;
/// The pointer has to stay this long before the film plays.
const REST: Duration = Duration::from_millis(400);
/// Model drawings and text openings kept, and how many models are drawn at once.
const KEPT_MAX: usize = 500;
const DRAWING_MAX: usize = 2;
const DRAWN_PX: u32 = 256;
/// A tile left alone this long starts to turn, this far (radians) a second.
const IDLE: Duration = Duration::from_secs(3);
const SPIN: f32 = 0.35;
const STEP: Duration = Duration::from_millis(70);
const TURNING_PX: u32 = 200;
/// Heavier models turn only under the pointer, and all kept for turning stay under this.
const SPIN_TRIS: usize = 200_000;
const KEPT_TRIS: usize = 2_500_000;
/// Small tiles put many models on screen: only this many turn in one step, the rest wait their turn.
const TURNING_MAX: usize = 24;

pub struct Clip {
    pub seconds: f64,
    pub frames: Vec<Arc<RenderImage>>,
}

struct Hover {
    path: PathBuf,
    player: Option<Player>,
    fraction: f64,
    moved: Instant,
    playing: bool,
    image: Option<Arc<RenderImage>>,
    shown_pts: f64,
    width: u32,
}

#[derive(Default)]
pub struct VideoTiles {
    clips: HashMap<PathBuf, Option<Arc<Clip>>>,
    queue: VecDeque<PathBuf>,
    /// The film whose moments are being read.
    reading: Option<PathBuf>,
    hover: Option<Hover>,
    hover_task: Option<Task<()>>,
    /// Seconds since the slideshow started.
    pub beat: u64,
    beating: Option<Task<()>>,
    /// A video tile was drawn since the last beat.
    seen: bool,
    drawn: HashMap<PathBuf, Option<Arc<RenderImage>>>,
    drawing: usize,
    snippets: HashMap<PathBuf, Option<Arc<str>>>,
    waves: HashMap<PathBuf, Option<Arc<Wave>>>,
    reading_waves: usize,
    /// The sound tile under the pointer: where across it, and since when the pointer rests.
    listening: Option<(PathBuf, f64, Instant)>,
    listening_task: Option<Task<()>>,
    /// 3D tiles that move: their meshes, their poses, and those drawn since the last step.
    meshes: HashMap<PathBuf, Option<Arc<Mesh>>>,
    poses: HashMap<PathBuf, Pose>,
    posed: HashSet<PathBuf>,
    turning: Option<Task<()>>,
    reading_mesh: bool,
}

struct Pose {
    yaw: f32,
    /// Resting since then: after a while it starts to turn.
    rest: Instant,
    /// Where the pointer is over it, as shares of its width and height.
    under: Option<(f32, f32)>,
    moved: bool,
    image: Option<Arc<RenderImage>>,
    previous: Option<Arc<RenderImage>>,
}

fn image_of(w: u32, h: u32, data: Vec<u8>) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(w, h, data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

fn picture(frame: &rf_player::Frame, width: u32) -> Option<Arc<RenderImage>> {
    let w = width.min(frame.width).max(2);
    let h = (u64::from(w) * u64::from(frame.height) / u64::from(frame.width.max(1))).max(2) as u32;
    image_of(w, h, rf_player::to_bgra(frame, w, h))
}

fn open(path: &Path) -> Option<Media> {
    let media = rf_player::open(path).ok()?;
    media.info().video.is_some().then_some(media)
}

fn read_clip(path: &Path) -> Option<Clip> {
    let media = open(path)?;
    let seconds = media.duration();
    let frames: Vec<_> = MOMENTS.iter().filter_map(|m| picture(&media.frame_at(seconds * m).ok()?, PEEK_WIDTH)).collect();
    if frames.is_empty() {
        log::warn!("video tile: no picture from {path:?}");
        return None;
    }
    Some(Clip { seconds, frames })
}

/// What the tiles need from the view that holds them.
pub trait HasVideoTiles: Sized + 'static {
    fn video_tiles(&mut self) -> &mut VideoTiles;
}

/// The film's moments, asked for if they are not there yet.
pub fn clip<V: HasVideoTiles>(view: &mut V, path: &Path, cx: &mut Context<V>) -> Option<Arc<Clip>> {
    let t = view.video_tiles();
    t.seen = true;
    if t.beating.is_none() {
        t.beating = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let go = this.update(cx, |v, cx| {
                let t = v.video_tiles();
                if !std::mem::take(&mut t.seen) {
                    t.beating = None;
                    return false;
                }
                t.beat += 1;
                cx.notify();
                true
            });
            if !matches!(go, Ok(true)) {
                return;
            }
        }));
    }
    if let Some(c) = t.clips.get(path) {
        return c.clone();
    }
    if t.reading.as_deref() != Some(path) && !t.queue.iter().any(|p| p == path) {
        t.queue.push_front(path.to_path_buf());
        // (what scrolled past long ago can wait to be asked for again)
        t.queue.truncate(40);
    }
    read_next(view, cx);
    None
}

/// One film at a time: decoding is done on the processor.
fn read_next<V: HasVideoTiles>(view: &mut V, cx: &mut Context<V>) {
    let t = view.video_tiles();
    if t.reading.is_some() {
        return;
    }
    let Some(path) = t.queue.pop_front() else { return };
    t.reading = Some(path.clone());
    cx.spawn(async move |this, cx| {
        let at = path.clone();
        let clip = cx.background_spawn(async move { read_clip(&at).map(Arc::new) }).await;
        let _ = this.update(cx, |v, cx| {
            let t = v.video_tiles();
            t.reading = None;
            if t.clips.len() >= CLIPS_MAX {
                for clip in std::mem::take(&mut t.clips).into_values().flatten() {
                    for frame in &clip.frames {
                        cx.drop_image(frame.clone(), None);
                    }
                }
            }
            t.clips.insert(path, clip);
            cx.notify();
            read_next(v, cx);
        });
    })
    .detach();
}

/// The pointer moved over a video tile, `fraction` of the way across it.
pub fn point<V: HasVideoTiles>(view: &mut V, path: &Path, fraction: f64, width: u32, cx: &mut Context<V>) {
    let fraction = fraction.clamp(0., 0.999);
    let t = view.video_tiles();
    if let Some(h) = t.hover.as_mut().filter(|h| h.path == path) {
        if (h.fraction - fraction).abs() < 0.004 {
            return;
        }
        h.fraction = fraction;
        h.moved = Instant::now();
        h.playing = false;
        if let Some(p) = &mut h.player {
            p.pause();
            let d = p.state().duration;
            p.seek(d * fraction);
        }
        cx.notify();
        return;
    }
    leave(view, None, cx);
    let t = view.video_tiles();
    t.hover = Some(Hover { path: path.to_path_buf(), player: None, fraction, moved: Instant::now(), playing: false, image: None, shown_pts: f64::NAN, width });
    let at = path.to_path_buf();
    t.hover_task = Some(cx.spawn(async move |this, cx| {
        let opening = at.clone();
        let Some(media) = cx.background_spawn(async move { open(&opening) }).await else { return };
        let _ = this.update(cx, |v, _| {
            let Some(h) = v.video_tiles().hover.as_mut().filter(|h| h.path == at) else { return };
            let mut p = Player::new(media, Box::new(NullSink::new(48000, 2)));
            p.set_mute(true);
            p.set_loop(true);
            let d = p.state().duration;
            p.seek(d * h.fraction);
            h.player = Some(p);
        });
        loop {
            cx.background_executor().timer(Duration::from_millis(16)).await;
            let Ok(job) = this.update(cx, |v, _| {
                let h = v.video_tiles().hover.as_mut()?;
                let p = h.player.as_mut()?;
                if !h.playing && h.moved.elapsed() >= REST {
                    p.play();
                    h.playing = true;
                }
                let frame = p.current_frame().filter(|f| f.pts != h.shown_pts)?;
                h.shown_pts = frame.pts;
                Some((frame, h.width))
            }) else {
                return;
            };
            let Some((frame, width)) = job else { continue };
            let image = cx.background_spawn(async move { picture(&frame, width) }).await;
            let _ = this.update(cx, |v, cx| {
                let Some(h) = v.video_tiles().hover.as_mut() else { return };
                if let Some(old) = std::mem::replace(&mut h.image, image) {
                    cx.drop_image(old, None);
                }
                cx.notify();
            });
        }
    }));
}

/// The pointer left `path` (`None`: whatever it was over).
pub fn leave<V: HasVideoTiles>(view: &mut V, path: Option<&Path>, cx: &mut Context<V>) {
    let t = view.video_tiles();
    if path.is_some_and(|p| t.hover.as_ref().is_none_or(|h| h.path != p)) {
        return;
    }
    let Some(h) = t.hover.take() else { return };
    t.hover_task = None;
    if let Some(image) = h.image {
        cx.drop_image(image, None);
    }
    // (stopping waits for the decoder; not on the UI thread)
    if let Some(player) = h.player {
        std::thread::spawn(move || drop(player));
    }
    cx.notify();
}

impl VideoTiles {
    /// The live picture of the tile under the pointer, and how far through the film it is.
    pub fn live(&self, path: &Path) -> Option<(Option<Arc<RenderImage>>, f32)> {
        let h = self.hover.as_ref().filter(|h| h.path == path)?;
        let through = match &h.player {
            Some(p) if h.playing => {
                let s = p.state();
                if s.duration > 0. { s.position / s.duration } else { 0. }
            }
            _ => h.fraction,
        };
        Some((h.image.clone(), through as f32))
    }
}

/// A 3D tile: still at first, turning when left alone, and posed by the pointer over it (across
/// turns it round, up and down tilts it).
pub fn model<V: HasVideoTiles>(view: &mut V, path: &Path, at: usize, still: Arc<RenderImage>, cx: &mut Context<V>) -> AnyElement {
    let t = view.video_tiles();
    t.posed.insert(path.to_path_buf());
    let pose = t.poses.entry(path.to_path_buf()).or_insert_with(|| Pose { yaw: models::View::default().yaw, rest: Instant::now(), under: None, moved: false, image: None, previous: None });
    let shown = pose.image.clone().unwrap_or(still);
    if t.turning.is_none() {
        turn(view, cx);
    }
    let across = std::rc::Rc::new(std::cell::Cell::new(None::<Bounds<Pixels>>));
    let measured = across.clone();
    let (p1, p2) = (path.to_path_buf(), path.to_path_buf());
    div()
        .id(("model", at))
        .relative()
        .size_full()
        .child(canvas(move |bounds, _, _| measured.set(Some(bounds)), |_, _, _, _| {}).absolute().size_full())
        .child(img(shown).size_full().object_fit(ObjectFit::Contain))
        .on_mouse_move(cx.listener(move |v, ev: &MouseMoveEvent, _, cx| {
            let Some(b) = across.get() else { return };
            if ev.pressed_button.is_none()
                && let Some(pose) = v.video_tiles().poses.get_mut(&p1)
            {
                let share = |at: Pixels, from: Pixels, long: Pixels| (f32::from(at - from) / f32::from(long).max(1.)).clamp(0., 1.);
                pose.under = Some((share(ev.position.x, b.origin.x, b.size.width), share(ev.position.y, b.origin.y, b.size.height)));
                pose.moved = true;
                cx.notify();
            }
        }))
        .on_hover(cx.listener(move |v, over: &bool, _, cx| {
            if !*over
                && let Some(pose) = v.video_tiles().poses.get_mut(&p2)
            {
                pose.under = None;
                pose.rest = Instant::now();
                cx.notify();
            }
        }))
        .into_any_element()
}

/// The clock of the turning tiles: it draws the next step of each on screen, and stops once none
/// is.
fn turn<V: HasVideoTiles>(view: &mut V, cx: &mut Context<V>) {
    view.video_tiles().turning = Some(cx.spawn(async move |this, cx| {
        let mut unseen = 0;
        let mut last = Instant::now();
        loop {
            cx.background_executor().timer(STEP).await;
            let passed = last.elapsed().as_secs_f32().min(0.3);
            last = Instant::now();
            let jobs = this.update(cx, |v, cx| {
                let t = v.video_tiles();
                if t.posed.is_empty() {
                    unseen += 1;
                    return None;
                }
                unseen = 0;
                let mut jobs = Vec::new();
                let mut wanted = None;
                for path in &t.posed {
                    let Some(pose) = t.poses.get_mut(path) else { continue };
                    let idle = pose.under.is_none() && pose.rest.elapsed() >= IDLE;
                    if !idle && !std::mem::take(&mut pose.moved) {
                        continue;
                    }
                    let mesh = match t.meshes.get(path) {
                        Some(Some(mesh)) => mesh.clone(),
                        Some(None) => continue,
                        None => {
                            pose.moved = pose.under.is_some();
                            wanted = Some(path.clone());
                            continue;
                        }
                    };
                    if idle && (mesh.tris.len() > SPIN_TRIS || jobs.len() >= TURNING_MAX) {
                        continue;
                    }
                    let mut view = models::View::default();
                    if let Some((x, y)) = pose.under {
                        pose.yaw = view.yaw + (x - 0.5) * std::f32::consts::TAU;
                        view.pitch = ((0.5 - y) * -2.8).clamp(-1.4, 1.4);
                    } else {
                        pose.yaw += SPIN * passed;
                    }
                    view.yaw = pose.yaw;
                    jobs.push((path.clone(), mesh, view));
                }
                if let Some(path) = wanted {
                    read_mesh(v, path, cx);
                }
                // (kept while nothing moves, so the tiles stay known without being redrawn)
                if !jobs.is_empty() {
                    v.video_tiles().posed.clear();
                }
                Some(jobs)
            });
            let Ok(jobs) = jobs else { return };
            let Some(jobs) = jobs else {
                if unseen > 8 {
                    let _ = this.update(cx, |v, cx| {
                        let t = v.video_tiles();
                        for pose in std::mem::take(&mut t.poses).into_values() {
                            for image in [pose.image, pose.previous].into_iter().flatten() {
                                cx.drop_image(image, None);
                            }
                        }
                        t.meshes.clear();
                        t.turning = None;
                    });
                    return;
                }
                continue;
            };
            if jobs.is_empty() {
                continue;
            }
            let drawn = cx
                .background_spawn(async move {
                    jobs.into_iter().map(|(path, mesh, view)| (path, image_of(TURNING_PX, TURNING_PX, models::render(&mesh, &view, TURNING_PX, TURNING_PX)))).collect::<Vec<_>>()
                })
                .await;
            let done = this.update(cx, |v, cx| {
                for (path, image) in drawn {
                    if let Some(pose) = v.video_tiles().poses.get_mut(&path) {
                        // (the one before last is dropped: the last may still be on screen)
                        if let Some(old) = std::mem::replace(&mut pose.previous, std::mem::replace(&mut pose.image, image)) {
                            cx.drop_image(old, None);
                        }
                    }
                }
                cx.notify();
            });
            if done.is_err() {
                return;
            }
        }
    }));
}

/// One model at a time is read in for turning.
fn read_mesh<V: HasVideoTiles>(view: &mut V, path: PathBuf, cx: &mut Context<V>) {
    let t = view.video_tiles();
    if t.reading_mesh {
        return;
    }
    t.reading_mesh = true;
    cx.spawn(async move |this, cx| {
        let at = path.clone();
        let mesh = cx.background_spawn(async move { models::load(&at).map(Arc::new) }).await;
        let _ = this.update(cx, |v, cx| {
            let t = v.video_tiles();
            t.reading_mesh = false;
            let held: usize = t.meshes.values().flatten().map(|m| m.tris.len()).sum();
            // (no room: it stays as it was drawn)
            let fits = mesh.as_ref().is_some_and(|m| held + m.tris.len() <= KEPT_TRIS);
            t.meshes.insert(path, mesh.filter(|_| fits));
            cx.notify();
        });
    })
    .detach();
}

/// The drawing of a 3D model, asked for if it is not there yet.
pub fn drawing<V: HasVideoTiles>(view: &mut V, path: &Path, cx: &mut Context<V>) -> Option<Arc<RenderImage>> {
    // (a prefab brings others with it: only small ones are drawn unasked)
    if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("prefab")) && std::fs::metadata(path).is_ok_and(|m| m.len() > 1024 * 1024) {
        return None;
    }
    let t = view.video_tiles();
    if let Some(d) = t.drawn.get(path) {
        return d.clone();
    }
    if t.drawing >= DRAWING_MAX {
        return None;
    }
    if t.drawn.len() >= KEPT_MAX {
        for image in std::mem::take(&mut t.drawn).into_values().flatten() {
            cx.drop_image(image, None);
        }
    }
    t.drawing += 1;
    // (the entry is made at once, so one model is not asked for twice)
    t.drawn.insert(path.to_path_buf(), None);
    let path = path.to_path_buf();
    cx.spawn(async move |this, cx| {
        let at = path.clone();
        let image = cx
            .background_spawn(async move { crate::models::load(&at).and_then(|m| crate::file_viewer::picture(&m, &crate::models::View::default(), DRAWN_PX, DRAWN_PX)) })
            .await;
        let _ = this.update(cx, |v, cx| {
            let t = v.video_tiles();
            t.drawing -= 1;
            t.drawn.insert(path, image);
            cx.notify();
        });
    })
    .detach();
    None
}

/// The first lines of a text file, read off the UI thread.
pub fn snippet<V: HasVideoTiles>(view: &mut V, path: &Path, cx: &mut Context<V>) -> Option<Arc<str>> {
    let t = view.video_tiles();
    if let Some(s) = t.snippets.get(path) {
        return s.clone();
    }
    if t.snippets.len() >= KEPT_MAX {
        t.snippets.clear();
    }
    t.snippets.insert(path.to_path_buf(), None);
    let path = path.to_path_buf();
    cx.spawn(async move |this, cx| {
        let at = path.clone();
        let text = cx.background_spawn(async move { crate::gallery::snippet_of(&at) }).await;
        let _ = this.update(cx, |v, cx| {
            v.video_tiles().snippets.insert(path, text);
            cx.notify();
        });
    })
    .detach();
    None
}

pub fn text_picture(text: &str, color: Hsla) -> AnyElement {
    div().size_full().p_2().overflow_hidden().font_family("Menlo").text_size(px(9.)).line_height(px(12.)).text_color(color).whitespace_nowrap().child(text.to_string()).into_any_element()
}

/// A film's tile over its thumbnail `base`: its length and corner slideshow at rest, the film
/// itself under the pointer.
pub fn film<V: HasVideoTiles>(view: &mut V, path: &Path, at: usize, width: f32, decode: u32, accent: Hsla, base: AnyElement, cx: &mut Context<V>) -> AnyElement {
    let clip = clip(view, path, cx);
    let live = view.video_tiles().live(path);
    let beat = view.video_tiles().beat;
    // (where the tile is in the window, for scrubbing by the pointer's place across it)
    let across = std::rc::Rc::new(std::cell::Cell::new(None::<Bounds<Pixels>>));
    let measured = across.clone();
    let (p1, p2) = (path.to_path_buf(), path.to_path_buf());
    div()
        .id(("film", at))
        .relative()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(base)
        .when(live.is_none(), |d| {
            let badge = h_flex().absolute().left(px(4.)).bottom(px(4.)).p_1().gap_1().rounded(px(4.)).bg(hsla(0., 0., 0., 0.6)).text_xs().text_color(gpui::white());
            let badge = badge.child(Icon::new(L::Play).size(px(12.)).text_color(gpui::white()));
            d.child(badge.when_some(clip.as_ref().filter(|_| width >= 110.), |b, c| b.child(length(c.seconds))))
                .when_some(clip.as_ref().filter(|_| width >= 80.), |d, c| d.child(peek(c, at, beat, (width * if width < 130. { 0.55 } else { 0.4 }).min(160.))))
        })
        .child(canvas(move |bounds, _, _| measured.set(Some(bounds)), |_, _, _, _| {}).absolute().size_full())
        .when_some(live, |d, (image, through)| {
            d.when_some(image, |d, image| d.child(img(image).absolute().size_full().bg(black()).object_fit(ObjectFit::Contain)))
                .child(div().absolute().left_0().bottom_0().h(px(3.)).w(relative(through.clamp(0., 1.))).bg(accent))
        })
        .on_mouse_move(cx.listener(move |v, ev: &MouseMoveEvent, _, cx| {
            let Some(b) = across.get() else { return };
            if ev.pressed_button.is_none() {
                let f = f32::from(ev.position.x - b.origin.x) / f32::from(b.size.width).max(1.);
                point(v, &p1, f64::from(f), decode, cx);
            }
        }))
        .on_hover(cx.listener(move |v, over: &bool, _, cx| {
            if !*over {
                leave(v, Some(&p2), cx);
            }
        }))
        .into_any_element()
}

/// A sound's waveform, asked for if it is not there yet.
fn wave<V: HasVideoTiles>(view: &mut V, path: &Path, cx: &mut Context<V>) -> Option<Arc<Wave>> {
    let t = view.video_tiles();
    if let Some(w) = t.waves.get(path) {
        return w.clone();
    }
    // (two at a time; the rest are asked for again at the next drawing)
    if t.reading_waves >= 2 {
        return None;
    }
    if t.waves.len() >= KEPT_MAX {
        t.waves.clear();
    }
    t.reading_waves += 1;
    t.waves.insert(path.to_path_buf(), None);
    let path = path.to_path_buf();
    cx.spawn(async move |this, cx| {
        let at = path.clone();
        let wave = cx.background_spawn(async move { audio::read(&at).map(Arc::new) }).await;
        let _ = this.update(cx, |v, cx| {
            let t = v.video_tiles();
            t.reading_waves -= 1;
            t.waves.insert(path, wave);
            cx.notify();
        });
    })
    .detach();
    None
}

/// The slideshow's clock, which stops once no moving tile is drawn.
fn keep_beat<V: HasVideoTiles>(view: &mut V, cx: &mut Context<V>) -> u64 {
    let t = view.video_tiles();
    t.seen = true;
    if t.beating.is_none() {
        t.beating = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let go = this.update(cx, |v, cx| {
                let t = v.video_tiles();
                if !std::mem::take(&mut t.seen) {
                    t.beating = None;
                    return false;
                }
                t.beat += 1;
                cx.notify();
                true
            });
            if !matches!(go, Ok(true)) {
                return;
            }
        }));
    }
    t.beat
}

/// A sound's tile: the whole waveform, with a fading close-up of one moment in the corner. Under
/// the pointer the close-up takes over and follows it; resting, it runs on from there, silently.
pub fn sound<V: HasVideoTiles>(view: &mut V, path: &Path, at: usize, width: f32, color: Hsla, accent: Hsla, base: AnyElement, cx: &mut Context<V>) -> AnyElement {
    let Some(wave) = wave(view, path, cx) else { return base };
    let beat = keep_beat(view, cx);
    let head = view.video_tiles().listening.as_ref().filter(|l| l.0 == path).map(|(_, f, since)| {
        let run = since.elapsed().saturating_sub(REST).as_secs_f64() / wave.seconds.max(0.1);
        (f + run).fract() as f32
    });
    let across = std::rc::Rc::new(std::cell::Cell::new(None::<Bounds<Pixels>>));
    let measured = across.clone();
    let (p1, p2) = (path.to_path_buf(), path.to_path_buf());
    let tile = div().id(("sound", at)).relative().size_full().overflow_hidden().child(canvas(move |bounds, _, _| measured.set(Some(bounds)), |_, _, _, _| {}).absolute().size_full());
    let tile = match head {
        Some(head) => {
            let (from, to) = audio::around(&wave, head);
            tile.child(div().absolute().left_0().right_0().top(relative(0.04)).h(relative(0.62)).child(audio::bars(wave.clone(), from, to, Some(head), color, accent)))
                .child(div().absolute().left_0().right_0().bottom(relative(0.04)).h(relative(0.24)).child(audio::bars(wave.clone(), 0., 1., Some(head), color, accent)))
        }
        None => {
            let step = (beat + at as u64) / 3;
            let moment = |s: u64| MOMENTS[(s % MOMENTS.len() as u64) as usize] as f32;
            let close = |m: f32| {
                let (from, to) = audio::around(&wave, m);
                audio::bars(wave.clone(), from, to, None, accent, accent)
            };
            tile.child(div().absolute().left_0().right_0().top(relative(0.25)).h(relative(0.5)).child(audio::bars(wave.clone(), 0., 1., None, color, color)))
                .when(width >= 80., |d| {
                    d.child(
                        div()
                            .absolute()
                            .right(px(4.))
                            .top(px(4.))
                            .w(relative(0.48))
                            .h(relative(0.3))
                            .rounded(px(4.))
                            .overflow_hidden()
                            .bg(hsla(0., 0., 0., 0.75))
                            .border_1()
                            .border_color(hsla(0., 0., 1., 0.3))
                            .child(
                                div()
                                    .size_full()
                                    .child(close(moment(step)))
                                    .with_animation(("close", at * 1000 + (step % 1000) as usize), Animation::new(Duration::from_millis(700)), |d, t| d.opacity(t)),
                            ),
                    )
                })
        }
    };
    let seconds = wave.seconds;
    tile.when(width >= 110., |d| d.child(div().absolute().left(px(4.)).top(px(4.)).px_1().rounded(px(4.)).bg(hsla(0., 0., 0., 0.6)).text_xs().text_color(gpui::white()).child(length(seconds))))
        .on_mouse_move(cx.listener(move |v, ev: &MouseMoveEvent, _, cx| {
            let Some(b) = across.get() else { return };
            if ev.pressed_button.is_none() {
                let f = (f32::from(ev.position.x - b.origin.x) / f32::from(b.size.width).max(1.)).clamp(0., 0.999);
                listen(v, &p1, f64::from(f), cx);
            }
        }))
        .on_hover(cx.listener(move |v, over: &bool, _, cx| {
            let t = v.video_tiles();
            if !*over && t.listening.as_ref().is_some_and(|l| l.0 == p2) {
                t.listening = None;
                t.listening_task = None;
                cx.notify();
            }
        }))
        .into_any_element()
}

fn listen<V: HasVideoTiles>(view: &mut V, path: &Path, fraction: f64, cx: &mut Context<V>) {
    let t = view.video_tiles();
    let new = t.listening.as_ref().is_none_or(|l| l.0 != path);
    if !new && t.listening.as_ref().is_some_and(|l| (l.1 - fraction).abs() < 0.004) {
        return;
    }
    t.listening = Some((path.to_path_buf(), fraction, Instant::now()));
    if new {
        t.listening_task = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(33)).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                return;
            }
        }));
    }
    cx.notify();
}

/// The corner slideshow of a tile at rest: the next moment fades in over the last one.
pub fn peek(clip: &Clip, at: usize, beat: u64, width: f32) -> AnyElement {
    let n = clip.frames.len() as u64;
    // each tile turns every third second, not all of them at once
    let step = (beat + at as u64) / 3;
    let now = clip.frames[(step % n) as usize].clone();
    let before = clip.frames[((step + n - 1) % n) as usize].clone();
    let size = now.size(0);
    let height = width * size.height.0 as f32 / size.width.0.max(1) as f32;
    div()
        .absolute()
        .right(px(5.))
        .top(px(5.))
        .w(px(width))
        .h(px(height))
        .rounded(px(5.))
        .overflow_hidden()
        .border_1()
        .border_color(hsla(0., 0., 1., 0.35))
        .child(img(before).absolute().size_full())
        .child(
            div()
                .absolute()
                .size_full()
                .child(img(now).size_full())
                .with_animation(("peek", at * 1000 + (step % 1000) as usize), Animation::new(Duration::from_millis(700)), |d, t| d.opacity(t)),
        )
        .into_any_element()
}

pub fn length(seconds: f64) -> String {
    let t = seconds.max(0.) as u64;
    if t >= 3600 { format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60) } else { format!("{}:{:02}", t / 60, t % 60) }
}
