//! Sound files you can see: the waveform in the preview (with play, a scrubber and mute) and on
//! tiles, where the pointer scrubs and a zoomed stretch follows it.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_player::{AudioSink, NullSink, Player};

use crate::theme::{self, Palette};

const PEAKS: usize = 4000;
const RATE: u32 = 8000;
/// A playing sound stops this long after its preview was last drawn (another file chosen, the
/// pane closed, another view or tab).
pub const UNSEEN: Duration = Duration::from_secs(1);
/// Longer recordings show their first half hour.
const MOST_SECONDS: f64 = 1800.;

pub struct Wave {
    pub seconds: f64,
    /// Loudest sample of each slice, 0 to 1 against the loudest of all.
    pub peaks: Vec<f32>,
}

pub fn is_sound(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    matches!(&*ext, "wav" | "mp3" | "m4a" | "aac" | "flac" | "ogg" | "opus" | "aif" | "aiff") && rf_player::can_open(path)
}

/// Decodes the whole file at a low rate: call off the UI thread.
pub fn read(path: &Path) -> Option<Wave> {
    let media = rf_player::open(path).ok()?;
    if !media.info().has_audio() {
        return None;
    }
    let seconds = media.duration().min(MOST_SECONDS);
    let total = (seconds * f64::from(RATE)) as usize;
    if total == 0 {
        return None;
    }
    let slices = total.min(PEAKS);
    let mut peaks = vec![0f32; slices];
    let mut at = 0;
    while at < total {
        let n = (total - at).min(RATE as usize * 4);
        let samples = media.audio(at as i64, n, RATE).ok()?;
        let len = samples.len().max(1);
        for (i, s) in samples.iter().enumerate() {
            // (channels are interleaved: the place in time is the share of the chunk)
            let slice = ((at + i * n / len) * slices / total).min(slices - 1);
            peaks[slice] = peaks[slice].max(s.abs());
        }
        at += n;
    }
    let loudest = peaks.iter().copied().fold(0f32, f32::max).max(1e-4);
    for p in &mut peaks {
        *p /= loudest;
    }
    Some(Wave { seconds, peaks })
}

/// The stretch `from..to` (shares of the whole) as bars; what lies before `head` is in `done`.
pub fn bars(wave: Arc<Wave>, from: f32, to: f32, head: Option<f32>, color: Hsla, done: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            let columns = (w / 2.) as usize;
            let n = wave.peaks.len();
            for c in 0..columns {
                let share = |c: usize| from + (to - from) * c as f32 / columns as f32;
                let (a, b) = (share(c), share(c + 1));
                if b <= 0. || a >= 1. {
                    continue;
                }
                let first = ((a.max(0.) * n as f32) as usize).min(n - 1);
                let last = ((b.min(1.) * n as f32) as usize).clamp(first + 1, n);
                let peak = wave.peaks[first..last].iter().copied().fold(0f32, f32::max);
                let tall = (peak * h).max(1.);
                let at = point(bounds.origin.x + px(c as f32 * 2.), bounds.origin.y + px((h - tall) / 2.));
                let ink = if head.is_some_and(|head| a < head) { done } else { color };
                window.paint_quad(fill(Bounds::new(at, size(px(1.3), px(tall))), ink));
            }
            if let Some(head) = head.filter(|h| *h >= from && *h <= to) {
                let x = bounds.origin.x + px(w * (head - from) / (to - from).max(1e-6));
                window.paint_quad(fill(Bounds::new(point(x, bounds.origin.y), size(px(1.), bounds.size.height)), gpui::white()));
            }
        },
    )
    .size_full()
}

/// The stretch around `at` that a zoomed view shows: about three seconds, or less of a short sound.
pub fn around(wave: &Wave, at: f32) -> (f32, f32) {
    let half = (1.5 / wave.seconds.max(0.01)).min(0.15) as f32;
    (at - half, at + half)
}

fn clock(t: f64) -> String {
    let t = t.max(0.);
    format!("{}:{:04.1}", t as u64 / 60, t % 60.)
}

/// The preview's sound player. It waits to be started.
pub struct AudioViewer {
    path: PathBuf,
    wave: Option<Arc<Wave>>,
    failed: bool,
    player: Option<Player>,
    muted: bool,
    /// Where the playhead is, as a share of the whole.
    head: f32,
    playing: bool,
    strip: Rc<Cell<Option<Bounds<Pixels>>>>,
    tick: Option<Task<()>>,
    /// When the player was last on screen: a sound nobody can see the controls of stops.
    drawn: Instant,
}

impl AudioViewer {
    pub fn new(path: PathBuf, cx: &mut Context<Self>) -> Self {
        let at = path.clone();
        cx.spawn(async move |this, cx| {
            let wave = cx.background_spawn(async move { read(&at).map(Arc::new) }).await;
            let _ = this.update(cx, |v, cx| {
                v.failed = wave.is_none();
                v.wave = wave;
                cx.notify();
            });
        })
        .detach();
        cx.on_release(|v: &mut Self, _| v.close()).detach();
        Self { path, wave: None, failed: false, player: None, muted: true, head: 0., playing: false, strip: Default::default(), tick: None, drawn: Instant::now() }
    }

    fn close(&mut self) {
        // (stopping waits for the decoder; not on the UI thread)
        if let Some(player) = self.player.take() {
            std::thread::spawn(move || drop(player));
        }
    }

    fn player(&mut self) -> Option<&mut Player> {
        if self.player.is_none() {
            let media = rf_player::open(&self.path).ok()?;
            let sink: Box<dyn AudioSink> = rf_player::wasapi_sink().unwrap_or_else(|_| Box::new(NullSink::new(48000, 2)));
            let mut p = Player::new(media, sink);
            p.set_mute(self.muted);
            let d = p.state().duration;
            p.seek(d * f64::from(self.head));
            self.player = Some(p);
        }
        self.player.as_mut()
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        let playing = self.playing;
        let Some(p) = self.player() else { return };
        if playing {
            p.pause();
        } else {
            p.play();
        }
        self.playing = !playing;
        self.drawn = Instant::now();
        // asking it to play is asking to hear it
        if self.playing && self.muted {
            self.mute(false);
        }
        self.follow(cx);
        cx.notify();
    }

    fn mute(&mut self, on: bool) {
        self.muted = on;
        if let Some(p) = &mut self.player {
            p.set_mute(on);
        }
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        self.tick = self.playing.then(|| {
            cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_millis(33)).await;
                let go = this.update(cx, |v, cx| {
                    if v.drawn.elapsed() > UNSEEN {
                        v.close();
                        v.playing = false;
                        v.muted = true;
                        cx.notify();
                        return false;
                    }
                    let Some(s) = v.player.as_ref().map(Player::state) else { return false };
                    if s.duration > 0. {
                        v.head = (s.position / s.duration) as f32;
                    }
                    v.playing = s.playing && !s.ended;
                    cx.notify();
                    v.playing
                });
                if !matches!(go, Ok(true)) {
                    return;
                }
            })
        });
    }

    fn seek_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some(b) = self.strip.get() else { return };
        self.head = (f32::from(x - b.origin.x) / f32::from(b.size.width).max(1.)).clamp(0., 0.999);
        let head = self.head;
        if let Some(p) = &mut self.player {
            let d = p.state().duration;
            p.seek(d * f64::from(head));
        }
        cx.notify();
    }
}

impl Render for AudioViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drawn = Instant::now();
        let p = Palette::for_window(window);
        let Some(wave) = self.wave.clone() else {
            let note = if self.failed { crate::i18n::tx("Bu ses okunamadı", "This sound could not be read") } else { crate::i18n::tx("Dalga biçimi çiziliyor…", "Reading the waveform…") };
            return div().size_full().p_4().text_sm().text_color(p.text_tertiary).child(note).into_any_element();
        };
        let (from, to) = around(&wave, self.head);
        let strip = self.strip.clone();
        let button = |id: &'static str, icon: L| div().id(id).p_1().rounded(theme::RADIUS_SM).cursor_pointer().hover(|s| s.bg(p.hover)).child(Icon::new(icon).size(px(16.)));
        v_flex()
            .size_full()
            .p_2()
            .gap_2()
            .child(div().flex_1().min_h_0().child(bars(wave.clone(), from, to, Some(self.head), p.text_tertiary, p.accent)))
            .child(
                div()
                    .id("wave-strip")
                    .relative()
                    .h(px(64.))
                    .flex_shrink_0()
                    .cursor_pointer()
                    .child(canvas(move |b, _, _| strip.set(Some(b)), |_, _, _, _| {}).absolute().size_full())
                    .child(bars(wave.clone(), 0., 1., Some(self.head), p.text_tertiary, p.accent))
                    .on_mouse_down(MouseButton::Left, cx.listener(|v, ev: &MouseDownEvent, _, cx| v.seek_to(ev.position.x, cx)))
                    .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| {
                        if ev.pressed_button == Some(MouseButton::Left) {
                            v.seek_to(ev.position.x, cx);
                        }
                    })),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(button("sound-play", if self.playing { L::Pause } else { L::Play }).on_click(cx.listener(|v, _, _, cx| v.toggle(cx))))
                    .child(button("sound-mute", if self.muted { L::VolumeX } else { L::Volume2 }).on_click(cx.listener(|v, _, _, cx| {
                        let on = !v.muted;
                        v.mute(on);
                        cx.notify();
                    })))
                    .child(div().flex_1())
                    .child(div().text_xs().text_color(p.text_secondary).when(self.muted, |d| d.opacity(0.6)).child(format!("{} / {}", clock(wave.seconds * f64::from(self.head)), clock(wave.seconds)))),
            )
            .into_any_element()
    }
}
