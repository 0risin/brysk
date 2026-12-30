//! Canvas page (Location::Gallery): every media, code, document and asset file under a folder and its subfolders on
//! one scrolling canvas, to look through for ideas. The walk, order and placing are `gallery`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_core::Entry;

use crate::fluent_menu::{self, Item as MenuItemRow, Menu, MenuIcon};
use crate::gallery::{self, Item, Kind, Order, Scan, Tile};
use crate::i18n::tx;
use crate::icons;
use crate::file_viewer;
use crate::image_cache::ImageCache;
use crate::models;
use crate::theme::{self, Palette};
use crate::video_tiles::{self, HasVideoTiles, VideoTiles};

pub const CTX: &str = "InspoCanvas";

actions!(
    inspo_canvas,
    [Left, Right, Up, Down, Peek, Enlarge, Back, Bigger, Smaller, Shuffle, NextOrder, NextFolder, PrevFolder, Bare]
);

/// The canvas's own keys. Its context is inside the list's, so these win over the list's keys.
pub fn bind(cx: &mut App) {
    let c = Some(CTX);
    cx.bind_keys([
        KeyBinding::new("left", Left, c),
        KeyBinding::new("right", Right, c),
        KeyBinding::new("up", Up, c),
        KeyBinding::new("down", Down, c),
        KeyBinding::new("space", Peek, c),
        KeyBinding::new("enter", Enlarge, c),
        KeyBinding::new("escape", Back, c),
        KeyBinding::new("cmd-=", Bigger, c),
        KeyBinding::new("cmd--", Smaller, c),
        KeyBinding::new("r", Shuffle, c),
        KeyBinding::new("s", NextOrder, c),
        KeyBinding::new("alt-down", NextFolder, c),
        KeyBinding::new("alt-up", PrevFolder, c),
        KeyBinding::new("h", Bare, c),
    ]);
}

const SIZES: [f32; 7] = [90., 130., 180., 240., 320., 420., 560.];
const GAP: f32 = 8.;
const PAD: f32 = 12.;
/// Room for the thumbnails of a screenful at any tile size.
const CACHE_FLOOR: usize = 256 * 1024 * 1024;
/// The kinds last chosen, kept for the next canvas while the app runs.
static KINDS: AtomicU8 = AtomicU8::new(gallery::EVERYTHING);

pub enum GalleryEvent {
    /// The selected item changed (Space and the preview pane follow it).
    Selected,
    QuickLook,
    ShowInFolder(PathBuf),
}

impl EventEmitter<GalleryEvent> for GalleryView {}

pub struct GalleryView {
    root: PathBuf,
    focus: FocusHandle,
    images: Entity<ImageCache>,
    scan: Option<Scan>,
    items: Vec<Item>,
    /// Indices into `items`, in the order on show.
    shown: Vec<u32>,
    tiles: Vec<Tile>,
    height: f32,
    /// What `tiles` was laid out for: (width, size step); `None` asks for a new layout.
    laid: Option<(i32, usize)>,
    order: Order,
    seed: u64,
    kinds: u8,
    videos: VideoTiles,
    /// The viewer of the enlarged item.
    viewer: Option<(PathBuf, AnyView)>,
    only: Option<PathBuf>,
    size: usize,
    /// Position in `shown`.
    selected: Option<usize>,
    enlarged: bool,
    /// The toolbar is put away.
    bare: bool,
    reveal: bool,
    area: Size<Pixels>,
    scroll: ScrollHandle,
    last_top: f32,
    take_focus: bool,
    _poll: Option<Task<()>>,
    _images_sub: Subscription,
}

impl HasVideoTiles for GalleryView {
    fn video_tiles(&mut self) -> &mut VideoTiles {
        &mut self.videos
    }
}

impl GalleryView {
    pub fn new(root: PathBuf, cx: &mut Context<Self>) -> Self {
        let images = cx.new(ImageCache::new);
        images.update(cx, |c, cx| c.set_floor(CACHE_FLOOR, cx));
        let sub = cx.observe(&images, |_, _, cx| cx.notify());
        let mut this = Self {
            scan: Some(Scan::start(root.clone())),
            root,
            focus: cx.focus_handle(),
            images,
            items: Vec::new(),
            shown: Vec::new(),
            tiles: Vec::new(),
            height: 0.,
            laid: None,
            order: Order::Folder,
            seed: seed(),
            kinds: KINDS.load(Ordering::Relaxed),
            videos: VideoTiles::default(),
            viewer: None,
            only: None,
            size: 3,
            selected: None,
            enlarged: false,
            bare: false,
            reveal: false,
            area: size(px(800.), px(600.)),
            scroll: ScrollHandle::new(),
            last_top: 0.,
            take_focus: true,
            _poll: None,
            _images_sub: sub,
        };
        this.poll(cx);
        this
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn target(&self) -> Option<(PathBuf, Entry)> {
        let it = self.item(self.selected?)?;
        Some((it.path(), it.entry.clone()))
    }

    /// DirectLook's arrow keys.
    pub fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.shown.is_empty() {
            return;
        }
        let last = self.shown.len() - 1;
        let next = match self.selected {
            Some(i) if forward => (i + 1).min(last),
            Some(i) => i.saturating_sub(1),
            None => 0,
        };
        self.select(next, cx);
    }

    fn toggle(&mut self, kind: Kind, cx: &mut Context<Self>) {
        self.kinds ^= kind.bit();
        KINDS.store(self.kinds, Ordering::Relaxed);
        self.restart(cx);
    }


    fn item(&self, at: usize) -> Option<&Item> {
        self.items.get(*self.shown.get(at)? as usize)
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        self._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
                let Ok(done) = this.update(cx, |v, cx| {
                    let Some(scan) = &v.scan else { return true };
                    let (batch, done) = scan.take();
                    if !batch.is_empty() {
                        v.items.extend(batch);
                        v.rearrange(cx);
                    }
                    if done {
                        v.scan = None;
                        cx.notify();
                    }
                    done
                }) else {
                    return;
                };
                if done {
                    return;
                }
            }
        }));
    }

    /// The order or the filter changed, or more arrived: the selection stays on its item.
    fn rearrange(&mut self, cx: &mut Context<Self>) {
        let held = self.selected.and_then(|i| self.shown.get(i).copied());
        self.shown = gallery::arrange(&self.items, self.order, self.seed, self.only.as_deref(), self.kinds);
        self.selected = held.and_then(|h| self.shown.iter().position(|&i| i == h));
        self.laid = None;
        cx.notify();
    }

    /// A new order or folder starts from the top.
    fn restart(&mut self, cx: &mut Context<Self>) {
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.enlarged = false;
        video_tiles::leave(self, None, cx);
        self.viewer = None;
        self.images.update(cx, |c, _| c.cancel_pending());
        self.rearrange(cx);
    }

    fn set_order(&mut self, order: Order, cx: &mut Context<Self>) {
        if order == Order::Random {
            self.seed = seed();
        }
        self.order = order;
        self.restart(cx);
    }

    fn zoom(&mut self, by: i32, cx: &mut Context<Self>) {
        self.size = (self.size as i32 + by).clamp(0, SIZES.len() as i32 - 1) as usize;
        self.laid = None;
        self.reveal = true;
        self.images.update(cx, |c, _| c.cancel_pending());
        cx.notify();
    }

    fn select(&mut self, at: usize, cx: &mut Context<Self>) {
        self.selected = Some(at);
        self.reveal = true;
        cx.emit(GalleryEvent::Selected);
        cx.notify();
    }

    fn arrow(&mut self, dx: i32, dy: i32, cx: &mut Context<Self>) {
        // enlarged, left/up is the one before and right/down the one after
        if self.enlarged {
            return self.step(dx + dy > 0, cx);
        }
        match self.selected {
            Some(i) => {
                if let Some(n) = gallery::neighbour(&self.tiles, i, dx, dy) {
                    self.select(n, cx);
                }
            }
            None if !self.shown.is_empty() => self.select(0, cx),
            None => {}
        }
    }

    /// Walks through the folders that have something to show, one at a time, ends included.
    fn step_folder(&mut self, forward: bool, cx: &mut Context<Self>) {
        let mut folders: Vec<&Path> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for it in self.items.iter().filter(|i| self.kinds & i.kind.bit() != 0) {
            if seen.insert(&*it.dir) {
                folders.push(&it.dir);
            }
        }
        let at = self.only.as_deref().and_then(|d| folders.iter().position(|f| *f == d));
        // (before the first folder is the whole canvas)
        let next = match (at, forward) {
            (None, true) => folders.first().copied(),
            (None, false) => None,
            (Some(i), true) => folders.get(i + 1).or(folders.get(i)).copied(),
            (Some(i), false) => i.checked_sub(1).and_then(|i| folders.get(i).copied()),
        };
        let next = next.map(Path::to_path_buf);
        if next != self.only {
            self.only = next;
            self.selected = None;
            self.restart(cx);
        }
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        if self.enlarged {
            self.enlarged = false;
            self.viewer = None;
            self.reveal = true;
        } else if self.only.is_some() {
            self.only = None;
            return self.restart(cx);
        } else {
            self.selected = None;
            cx.emit(GalleryEvent::Selected);
        }
        cx.notify();
    }

    fn open(&self, at: usize, cx: &mut Context<Self>) {
        if let Some(it) = self.item(at) {
            crate::folder_view::open_in_background(it.path(), cx);
        }
    }

    fn context_menu(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(it) = self.item(at).cloned() else { return };
        self.select(at, cx);
        self.reveal = false;
        let me = cx.entity().downgrade();
        let path = it.path();
        let row = |label: &'static str, icon: L, run: Box<dyn Fn(&mut GalleryView, &mut Context<GalleryView>)>| {
            let me = me.clone();
            MenuItemRow::action(label, MenuIcon::Lucide(icon), move |_, cx| {
                let _ = me.update(cx, |v, cx| run(v, cx));
            })
        };
        let (p1, p2, dir) = (path.clone(), path.clone(), it.dir.to_path_buf());
        let items = vec![
            row(tx("Aç", "Open"), L::SquareArrowOutUpRight, Box::new(move |v, cx| v.open(at, cx))),
            row(tx("Klasöründe göster", "Show in folder"), L::FolderOpen, Box::new(move |_, cx| cx.emit(GalleryEvent::ShowInFolder(p1.clone())))),
            row(
                tx("Yalnızca bu klasör", "Only this folder"),
                L::Folder,
                Box::new(move |v, cx| {
                    v.only = Some(dir.clone());
                    v.selected = None;
                    v.restart(cx);
                }),
            ),
            row(tx("Yolu kopyala", "Copy path"), L::Copy, Box::new(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(p2.to_string_lossy().into_owned())))),
        ];
        fluent_menu::show(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }

    /// Scrolls so that the selected tile is on screen.
    fn reveal_selected(&mut self) {
        if !std::mem::take(&mut self.reveal) {
            return;
        }
        let Some(t) = self.selected.and_then(|i| self.tiles.get(i)) else { return };
        let view = f32::from(self.area.height);
        let top = -f32::from(self.scroll.offset().y);
        let (from, to) = (t.y + PAD, t.y + t.h + PAD);
        let new = if from < top || t.h > view { from - GAP } else if to > top + view { to - view + GAP } else { return };
        self.scroll.set_offset(point(px(0.), px(-new.max(0.))));
    }

    fn layout(&mut self) {
        let width = (f32::from(self.area.width) - PAD * 2.).max(1.);
        let key = (width as i32, self.size);
        if self.laid != Some(key) {
            let ratios = self.shown.iter().map(|&i| self.items[i as usize].ratio);
            (self.tiles, self.height) = gallery::masonry(ratios, width, SIZES[self.size], GAP);
            self.laid = Some(key);
        }
    }

    fn render_tile(&mut self, at: usize, p: &Palette, scale: f32, cx: &mut Context<Self>) -> AnyElement {
        let (t, it) = (self.tiles[at], self.items[self.shown[at] as usize].clone());
        let want = t.w.max(t.h) * scale;
        let px_size = if want <= 220. { 192 } else if want <= 420. { 256 } else { 384 };
        let path = it.path();
        let picture = match it.kind {
            Kind::Model if models::can_draw(&it.entry.ext) && !it.entry.is_cloud_placeholder() => video_tiles::drawing(self, &path, cx),
            Kind::Audio | Kind::Code => None,
            // (a text asset shows its first lines, not the system's blank page)
            Kind::Asset if it.snippet.is_some() => None,
            _ => self.images.update(cx, |c, cx| c.thumbnail(&it.dir, &it.entry, px_size, cx)),
        };
        let selected = self.selected == Some(at);
        // (a picture shows what it is; the rest are told apart by name)
        let named = !matches!(it.kind, Kind::Image | Kind::Video) || (it.entry.is_cloud_placeholder() && picture.is_none());
        div()
            .id(("canvas-tile", at))
            .absolute()
            .left(px(t.x + PAD))
            .top(px(t.y + PAD))
            .w(px(t.w))
            .h(px(t.h))
            .rounded(px(6.))
            .overflow_hidden()
            .bg(p.hover)
            .border_2()
            .border_color(if selected { p.accent } else { transparent_black() })
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .child({
                let base = match (picture.clone(), &it.snippet) {
                    (Some(image), _) => img(image).size_full().object_fit(ObjectFit::Contain).into_any_element(),
                    (None, Some(text)) => video_tiles::text_picture(text, p.text_secondary),
                    (None, None) => {
                        let icon = if it.entry.is_cloud_placeholder() {
                            L::Cloud
                        } else if it.kind == Kind::Audio {
                            L::Play
                        } else {
                            icons::icon_for(icons::category(&it.entry))
                        };
                        Icon::new(icon).size(px(28.)).text_color(p.text_tertiary).into_any_element()
                    }
                };
                // (a drawn model turns and follows the pointer)
                let drawn = picture.clone().filter(|_| it.kind == Kind::Model && models::can_draw(&it.entry.ext) && !it.entry.is_cloud_placeholder());
                if let Some(still) = drawn {
                    video_tiles::model(self, &path, at, still, cx)
                } else if it.kind == Kind::Audio && !it.entry.is_cloud_placeholder() && crate::audio::is_sound(&path) {
                    video_tiles::sound(self, &path, at, t.w, p.text_tertiary, p.accent, base, cx)
                } else if it.kind == Kind::Video && !it.entry.is_cloud_placeholder() && rf_player::can_open(&path) {
                    video_tiles::film(self, &path, at, t.w, px_size.max(384) as u32, p.accent, base, cx)
                } else {
                    base
                }
            })
            // (only in the cloud: a picture from the provider, nothing downloaded)
            .when(it.entry.is_cloud_placeholder(), |d| {
                d.child(div().absolute().top_1().right_1().p_0p5().rounded(px(4.)).bg(hsla(0., 0., 0., 0.6)).child(Icon::new(L::Cloud).size(px(14.)).text_color(gpui::white())))
            })
            .when(named, |d| {
                d.child(div().absolute().left_0().right_0().bottom_0().px_2().py_0p5().bg(hsla(0., 0., 0., 0.6)).text_xs().text_color(gpui::white()).overflow_hidden().whitespace_nowrap().text_ellipsis().child(it.entry.name.to_string()))
            })
            .on_click(cx.listener(move |v, ev: &ClickEvent, window, cx| {
                v.focus.focus(window, cx);
                v.select(at, cx);
                v.reveal = false;
                if ev.click_count() >= 2 {
                    video_tiles::leave(v, None, cx);
                    v.enlarged = true;
                }
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(move |v, _, window, cx| v.context_menu(at, window, cx)))
            .map(|d| draggable(d, path))
            .into_any_element()
    }

    fn render_toolbar(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let button = |id: &'static str, label: String, on: bool| {
            div()
                .id(id)
                .px_2()
                .py_1()
                .rounded(theme::RADIUS_SM)
                .text_sm()
                .cursor_pointer()
                .text_color(if on { p.text } else { p.text_secondary })
                .when(on, |d| d.bg(p.selection))
                .hover(|s| s.bg(p.hover))
                .child(label)
        };
        let order = |id, label: &'static str, o: Order, cx: &mut Context<Self>| {
            button(id, label.to_string(), self.order == o).on_click(cx.listener(move |v, _, _, cx| v.set_order(o, cx)))
        };
        let kind = |id, label: &'static str, kind: Kind, cx: &mut Context<Self>| {
            button(id, label.to_string(), self.kinds & kind.bit() != 0).on_click(cx.listener(move |v, _, _, cx| v.toggle(kind, cx)))
        };
        let count = match &self.scan {
            Some(_) => format!("{} · {}", self.shown.len(), tx("taranıyor…", "scanning…")),
            None if self.items.len() >= gallery::MAX_ITEMS => format!("{} · {}", self.shown.len(), tx("sınıra ulaşıldı", "limit reached")),
            None => self.shown.len().to_string(),
        };
        h_flex()
            .flex_wrap()
            .px_3()
            .py_1p5()
            .gap_1()
            .border_b_1()
            .border_color(p.divider)
            .child(order("canvas-folder", tx("Klasör sırası", "By folder"), Order::Folder, cx))
            .child(order("canvas-newest", tx("En yeni", "Newest"), Order::Newest, cx))
            .child(order("canvas-random", tx("Karıştır", "Shuffle"), Order::Random, cx))
            .child(div().w(px(1.)).h(px(16.)).mx_2().bg(p.divider))
            .child(kind("canvas-images", tx("Resimler", "Images"), Kind::Image, cx))
            .child(kind("canvas-only-videos", tx("Videolar", "Videos"), Kind::Video, cx))
            .child(kind("canvas-models", tx("3B", "3D"), Kind::Model, cx))
            .child(kind("canvas-audio", tx("Ses", "Audio"), Kind::Audio, cx))
            .child(kind("canvas-code", tx("Kod", "Code"), Kind::Code, cx))
            .child(kind("canvas-docs", tx("Belgeler", "Docs"), Kind::Doc, cx))
            .child(kind("canvas-assets", tx("Varlıklar", "Assets"), Kind::Asset, cx))
            .when_some(self.only.as_ref(), |d, only| {
                let name = only.file_name().map_or_else(|| only.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned());
                d.child(button("canvas-only", format!("{name}  ✕"), true).on_click(cx.listener(|v, _, _, cx| {
                    v.only = None;
                    v.restart(cx);
                })))
            })
            .child(div().flex_1())
            .child(div().px_2().text_xs().text_color(p.text_tertiary).child(count))
            .when(self.selected.is_some(), |d| {
                d.child(button("canvas-enlarge", tx("Büyüt", "Enlarge").to_string(), self.enlarged).on_click(cx.listener(|v, _, _, cx| {
                    v.enlarged = !v.enlarged;
                    cx.notify();
                })))
            })
            .child(button("canvas-preview", tx("Önizleme", "Preview").to_string(), cx.global::<crate::settings::Settings>().preview_open).on_click(cx.listener(|_, _, window, cx| {
                window.dispatch_action(Box::new(crate::actions::TogglePreview), cx)
            })))
            .child(button("canvas-close", tx("Listeye dön", "Back to list").to_string(), false).on_click(cx.listener(|_, _, window, cx| {
                window.dispatch_action(Box::new(crate::actions::ViewCanvas), cx)
            })))
            .child(button("canvas-smaller", "−".into(), false).on_click(cx.listener(|v, _, _, cx| v.zoom(-1, cx))))
            .child(button("canvas-bigger", "+".into(), false).on_click(cx.listener(|v, _, _, cx| v.zoom(1, cx))))
            .into_any_element()
    }

    fn render_enlarged(&mut self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.enlarged {
            return None;
        }
        let at = self.selected?;
        let it = self.item(at)?.clone();
        let path = it.path();
        if file_viewer::previews(&path) {
            if self.viewer.as_ref().is_none_or(|(p, _)| *p != path) {
                self.viewer = Some((path.clone(), file_viewer::view(path.clone(), false, window, cx)));
            }
            let view = self.viewer.as_ref().map(|(_, v)| v.clone())?;
            return Some(
                v_flex()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .occlude()
                    .bg(p.window_bg)
                    .child(
                        h_flex().px_2().py_1().gap_2().child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_xs().text_color(p.text_secondary).child(path.to_string_lossy().into_owned())).child(
                            div().id("canvas-viewer-close").px_2().cursor_pointer().child("✕").on_click(cx.listener(|v, _, _, cx| v.back(cx))),
                        ),
                    )
                    .child(div().flex_1().min_h_0().child(view))
                    .into_any_element(),
            );
        }
        self.viewer = None;
        let picture = self.images.update(cx, |c, cx| c.pane_picture(&it.dir, &it.entry, 1600, cx).or_else(|| c.thumbnail(&it.dir, &it.entry, 384, cx)));
        Some(
            v_flex()
                .id("canvas-enlarged")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .bg(p.window_bg)
                .p_4()
                .gap_2()
                .on_click(cx.listener(|v, _, _, cx| v.back(cx)))
                .child(
                    div()
                        .id("canvas-large-picture")
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .when_some(picture, |d, image| d.child(img(image).size_full().object_fit(ObjectFit::Contain)))
                        .map(|d| draggable(d, path.clone())),
                )
                .child(div().text_xs().text_center().text_color(p.text_secondary).child(path.to_string_lossy().into_owned()))
                .into_any_element(),
        )
    }
}


/// Dragging a picture out hands the file to the app it is dropped on.
fn draggable(d: Stateful<Div>, path: PathBuf) -> Stateful<Div> {
    #[cfg(target_os = "macos")]
    {
        let files = FileDragPaths::new([(path.clone(), false)].into_iter());
        d.on_drag(ExternalPaths([path].into_iter().collect()), |_, _, _, cx| cx.new(|_| DragGhost))
            .external_drag_payload(move |_: &ExternalPaths, _, _| Some(ExternalDragPayload::Files(files.clone())))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        d
    }
}

struct DragGhost;

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size(px(28.)).child(Icon::new(L::FileImage).size(px(28.)))
    }
}

fn seed() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64)
}

impl Render for GalleryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.take_focus) {
            let focus = self.focus.clone();
            cx.on_next_frame(window, move |_, window, cx| focus.focus(window, cx));
        }
        let p = Palette::for_window(window);
        self.layout();
        self.reveal_selected();

        let view = f32::from(self.area.height);
        let top = (-f32::from(self.scroll.offset().y)).clamp(0., (self.height + PAD * 2. - view).max(0.));
        // a long jump: what was queued for the screen left behind is not wanted any more
        if (top - self.last_top).abs() > view * 2. {
            self.images.update(cx, |c, _| c.cancel_pending());
        }
        self.last_top = top;
        let (from, to) = (top - view * 0.5, top + view * 1.5);
        let visible: Vec<usize> = self.tiles.iter().enumerate().filter(|(_, t)| t.y + t.h >= from && t.y <= to).map(|(i, _)| i).collect();
        let scale = window.scale_factor();
        let mut canvas_area = div().relative().w_full().h(px(self.height + PAD * 2.));
        for at in visible {
            canvas_area = canvas_area.child(self.render_tile(at, &p, scale, cx));
        }

        let this = cx.entity();
        let probe = canvas(
            move |bounds, window, cx| {
                let changed = this.update(cx, |v, cx| {
                    let changed = v.area != bounds.size;
                    if changed {
                        v.area = bounds.size;
                        cx.notify();
                    }
                    changed
                });
                if changed {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();

        let empty = self.shown.is_empty().then(|| {
            let text = if self.scan.is_some() { tx("Dosyalar aranıyor…", "Looking for files…") } else { tx("Burada gösterilecek dosya yok", "Nothing to show here") };
            div().absolute().size_full().flex().items_center().justify_center().text_color(p.text_tertiary).child(text)
        });
        let enlarged = self.render_enlarged(&p, window, cx);
        let toolbar = (!self.bare).then(|| self.render_toolbar(&p, cx));

        v_flex()
            .id("inspo-canvas")
            .size_full()
            .key_context(CTX)
            .track_focus(&self.focus)
            .on_action(cx.listener(|v, _: &Left, _, cx| v.arrow(-1, 0, cx)))
            .on_action(cx.listener(|v, _: &Right, _, cx| v.arrow(1, 0, cx)))
            .on_action(cx.listener(|v, _: &Up, _, cx| v.arrow(0, -1, cx)))
            .on_action(cx.listener(|v, _: &Down, _, cx| v.arrow(0, 1, cx)))
            .on_action(cx.listener(|v, _: &Peek, _, cx| {
                if v.selected.is_some() {
                    cx.emit(GalleryEvent::QuickLook);
                }
            }))
            .on_action(cx.listener(|v, _: &Enlarge, _, cx| {
                v.enlarged = v.selected.is_some() && !v.enlarged;
                v.reveal = true;
                cx.notify();
            }))
            .on_action(cx.listener(|v, _: &Back, _, cx| v.back(cx)))
            .on_action(cx.listener(|v, _: &Bigger, _, cx| v.zoom(1, cx)))
            .on_action(cx.listener(|v, _: &Smaller, _, cx| v.zoom(-1, cx)))
            .on_action(cx.listener(|v, _: &Shuffle, _, cx| v.set_order(Order::Random, cx)))
            .on_action(cx.listener(|v, _: &NextOrder, _, cx| {
                let next = match v.order {
                    Order::Folder => Order::Newest,
                    Order::Newest => Order::Random,
                    Order::Random => Order::Folder,
                };
                v.set_order(next, cx)
            }))
            .on_action(cx.listener(|v, _: &NextFolder, _, cx| v.step_folder(true, cx)))
            .on_action(cx.listener(|v, _: &PrevFolder, _, cx| v.step_folder(false, cx)))
            .on_action(cx.listener(|v, _: &Bare, _, cx| {
                v.bare = !v.bare;
                cx.notify();
            }))
            .children(toolbar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(probe)
                    .child(div().id("canvas-scroll").size_full().overflow_y_scroll().track_scroll(&self.scroll).child(canvas_area))
                    .children(empty)
                    .children(enlarged),
            )
    }
}
