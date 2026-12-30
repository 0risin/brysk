//! Looking inside a file without editing it: the 3D inspector (orbit, pan, zoom, shading modes,
//! grid, statistics) and the read-only code viewer (highlighting, line numbers, search,
//! folding). The same views serve a window of their own, the preview pane and the canvas.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::component::input::{Editor, EditorState, RangeDecoration, RangeDecorationCollection, RangeDecorationStyle, Search};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::studio::Studio;
use crate::i18n::tx;
use crate::look::viewer::{self as look, Probe, Viewer};
use crate::models::{self, Mesh, Shading, View};
use crate::theme::{self, Palette};

/// Larger text files are left to a real editor.
const MAX_TEXT: u64 = 4 * 1024 * 1024;

/// The highlighter's name for a file the code viewer opens; `None` for any other file.
pub fn language(path: &Path) -> Option<&'static str> {
    if path.file_name().is_some_and(|n| matches!(n.to_str(), Some("Makefile" | "Dockerfile" | ".gitignore" | ".gitattributes" | ".env"))) {
        return Some("bash");
    }
    Some(match &*path.extension()?.to_str()?.to_ascii_lowercase() {
        "rs" => "rust",
        "cs" => "csharp",
        "c" | "h" => "c",
        "cpp" | "cc" | "hpp" | "shader" | "hlsl" | "glsl" | "cginc" | "compute" | "metal" => "cpp",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "ts" => "typescript",
        "tsx" => "tsx",
        "py" => "python",
        "go" => "go",
        "java" => "java",
        "kt" => "kotlin",
        "swift" => "swift",
        "rb" | "gd" => "ruby",
        "php" => "php",
        "lua" => "lua",
        "sql" => "sql",
        "sh" | "bash" | "zsh" | "command" => "bash",
        "ps1" => "powershell",
        "html" | "htm" | "vue" | "svelte" => "html",
        "xml" | "uxml" | "plist" | "svgz" | "csproj" => "xml",
        "css" | "scss" | "uss" => "css",
        "json" | "jsonc" | "asmdef" | "asmref" | "shadergraph" | "shadersubgraph" | "inputactions" => "json",
        "yaml" | "yml" | "unity" | "prefab" | "asset" | "meta" | "mat" | "anim" | "controller" | "overridecontroller" | "vfx" | "physicmaterial" | "physicsmaterial2d" | "mixer" | "playable" | "signal" | "rendertexture" | "cubemap" | "terrainlayer" | "spriteatlas" | "lighting" | "preset" => "yaml",
        "toml" => "toml",
        "txt" | "log" | "ini" | "cfg" | "lock" | "srt" | "vtt" | "nfo" | "bat" | "cmd" | "dart" | "zig" | "tres" | "tscn" => "text",
        _ => return None,
    })
}

/// Whether this file opens in one of these viewers.
pub fn handles(path: &Path) -> bool {
    let model = path.extension().and_then(|x| x.to_str()).is_some_and(models::can_draw);
    let text = language(path).is_some() && std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MAX_TEXT && !dataless(&m));
    let unity = is_unity(path) && std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= crate::unity::MAX_FILE && !dataless(&m));
    (model || text || unity) && path.is_file()
}

/// Documents whose text macOS can read out for us.
const WORDY: [&str; 1] = ["doc"];

fn extension(path: &Path) -> String {
    path.extension().and_then(|x| x.to_str()).unwrap_or_default().to_ascii_lowercase()
}

/// Which of Brysk's own look viewers shows this file (PDF pages, Office documents, archives,
/// video and sound with a player, fonts, mail), if one does.
fn borrowed(path: &Path) -> bool {
    let ours = std::fs::metadata(path).is_ok_and(|m| m.is_file() && !dataless(&m));
    ours && matches!(look::pick(&Probe::read(path)).name(), "pdf" | "document" | "archive" | "video" | "font" | "email" | "markdown")
}

/// Whether the preview pane and the canvas can show this file's contents. Wider than
/// [`handles`]: a double click on a document still goes to its own app.
pub fn previews(path: &Path) -> bool {
    let ext = extension(path);
    let text = matches!(&*ext, "csv" | "tsv" | "doc");
    handles(path) || (text && std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MAX_TEXT && !dataless(&m))) || borrowed(path)
}

fn is_unity(path: &Path) -> bool {
    matches!(&*extension(path), "unity" | "prefab")
}

/// Whether the file's contents are only in the cloud: nothing may open it for a preview.
pub(crate) fn cloud_only(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| dataless(&m))
}

/// A cloud placeholder: reading it would download it.
fn dataless(m: &std::fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        std::os::macos::fs::MetadataExt::st_flags(m) & 0x4000_0000 != 0
    }
    // (OFFLINE, RECALL_ON_OPEN, RECALL_ON_DATA_ACCESS: OneDrive's "online-only")
    #[cfg(windows)]
    {
        std::os::windows::fs::MetadataExt::file_attributes(m) & (0x1000 | 0x4_0000 | 0x40_0000) != 0
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = m;
        false
    }
}

/// The view of a file [`previews`] said yes to. `compact` is the preview pane's.
pub fn view(path: PathBuf, compact: bool, window: &mut Window, cx: &mut App) -> AnyView {
    let ext = extension(&path);
    if crate::audio::is_sound(&path) {
        cx.new(|cx| crate::audio::AudioViewer::new(path, cx)).into()
    } else if is_unity(&path) {
        cx.new(|cx| UnityViewer::new(path, compact, window, cx)).into()
    } else if models::can_draw(&ext) {
        cx.new(|cx| ModelViewer::new(path, compact, cx)).into()
    } else if matches!(&*extension(&path), "csv" | "tsv") {
        cx.new(|_| TableViewer::new(path)).into()
    } else if language(&path).is_some() || ext == "doc" {
        cx.new(|cx| CodeViewer::new(path, compact, window, cx)).into()
    } else {
        cx.new(|cx| LookHost::new(path, cx)).into()
    }
}

/// A window of its own for the file.
pub fn open(path: PathBuf, cx: &mut App) {
    let title = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(size(px(1100.), px(760.)), cx)),
        titlebar: Some(TitlebarOptions { title: Some(title.into()), ..Default::default() }),
        ..Default::default()
    };
    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
        let inner = view(path, false, window, cx);
        cx.new(|_| FileWindow(inner))
    });
    match opened {
        Ok((handle, _)) => {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
        }
        Err(e) => log::error!("open viewer: {e:#}"),
    }
}

struct FileWindow(AnyView);

impl Render for FileWindow {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        div().size_full().bg(p.window_bg).text_color(p.text).child(self.0.clone())
    }
}

fn button(id: &'static str, label: &str, on: bool, p: &Palette) -> Stateful<Div> {
    let hover = p.hover;
    div()
        .id(id)
        .px_2()
        .py_0p5()
        .rounded(theme::RADIUS_SM)
        .text_xs()
        .cursor_pointer()
        .text_color(if on { p.text } else { p.text_secondary })
        .when(on, |d| d.bg(p.selection))
        .hover(move |s| s.bg(hover))
        .child(label.to_string())
}

fn open_outside(path: PathBuf) {
    std::thread::spawn(move || {
        if let Err(e) = rf_win::openrules::open(&path) {
            log::warn!("open {path:?}: {e}");
        }
    });
}

// ---------- borrowed from Quick Look ----------

pub struct LookHost {
    viewer: Option<Box<dyn Viewer>>,
}

impl LookHost {
    fn new(path: PathBuf, cx: &mut Context<Self>) -> Self {
        if !cx.has_global::<crate::look::config::LookSettings>() {
            cx.set_global(crate::look::config::LookSettings::load());
        }
        cx.on_release(|v: &mut Self, _| {
            if let Some(viewer) = &mut v.viewer {
                viewer.cleanup();
            }
        })
        .detach();
        // opening reads an index or a PDF's first page: not on the UI thread
        cx.spawn(async move |this, cx| {
            let probe = cx.background_spawn(async move { Probe::read(&path) }).await;
            let Ok((mut viewer, load)) = this.update(cx, |_, _| {
                let viewer = look::pick(&probe);
                let load = viewer.loader();
                (viewer, load)
            }) else {
                return;
            };
            let probe = match load {
                Some(load) => {
                    let (probe, loaded) = cx.background_spawn(async move {
                        let loaded = load(&probe);
                        (probe, loaded)
                    })
                    .await;
                    viewer.take_loaded(loaded);
                    probe
                }
                None => probe,
            };
            let _ = this.update(cx, |v, cx| {
                crate::look::viewers::video::EMBEDDED.store(true, std::sync::atomic::Ordering::Relaxed);
                viewer.prepare(&probe, cx);
                crate::look::viewers::video::EMBEDDED.store(false, std::sync::atomic::Ordering::Relaxed);
                v.viewer = Some(viewer);
                cx.notify();
            });
        })
        .detach();
        Self { viewer: None }
    }
}

impl Render for LookHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        match &mut self.viewer {
            Some(v) => div().size_full().overflow_hidden().child(v.render(window, cx)),
            None => div().size_full().p_4().text_sm().text_color(p.text_tertiary).child(tx("Açılıyor…", "Opening…")),
        }
    }
}

// ---------- Unity ----------

/// Past this a prefab, like any scene, is rendered only when asked.
const RENDER_UNASKED: u64 = 4 * 1024 * 1024;

pub struct UnityViewer {
    path: PathBuf,
    bytes: u64,
    model: Option<Entity<ModelViewer>>,
    text: Option<Entity<CodeViewer>>,
    show_model: bool,
    compact: bool,
}

impl UnityViewer {
    fn new(path: PathBuf, compact: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let bytes = std::fs::metadata(&path).map_or(0, |m| m.len());
        let prefab = extension(&path) == "prefab" && bytes <= RENDER_UNASKED;
        let model = prefab.then(|| cx.new(|cx| ModelViewer::new(path.clone(), compact, cx)));
        let text = (bytes <= MAX_TEXT).then(|| cx.new(|cx| CodeViewer::new(path.clone(), compact, window, cx)));
        Self { path, bytes, model, text, show_model: prefab, compact }
    }

    fn render_it(&mut self, cx: &mut Context<Self>) {
        if self.model.is_none() {
            let (path, compact) = (self.path.clone(), self.compact);
            self.model = Some(cx.new(|cx| ModelViewer::new(path, compact, cx)));
        }
        self.show_model = true;
        cx.notify();
    }
}

impl Render for UnityViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let size = self.bytes as f64 / 1_048_576.;
        let bar = h_flex()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(p.divider)
            .child(button("unity-3d", tx("3B çiz", "Render 3D"), self.show_model, &p).on_click(cx.listener(|v, _, _, cx| v.render_it(cx))))
            .child(button("unity-text", tx("Metin", "Text"), !self.show_model, &p).on_click(cx.listener(|v, _, _, cx| {
                v.show_model = false;
                cx.notify();
            })))
            .child(div().flex_1())
            .child(div().text_xs().text_color(p.text_tertiary).child(format!("{size:.1} MB")));
        let body = match (&self.model, &self.text) {
            (Some(m), _) if self.show_model => m.clone().into_any_element(),
            (_, Some(t)) if !self.show_model => t.clone().into_any_element(),
            _ => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .text_sm()
                .text_color(p.text_secondary)
                .child(if size > 50. {
                    tx("Büyük dosya: \"3B çiz\" bir süre alabilir", "A large file: \"Render 3D\" can take a while")
                } else {
                    tx("Görmek için \"3B çiz\"e basın", "Press \"Render 3D\" to see it")
                })
                .into_any_element(),
        };
        v_flex().size_full().child(bar).child(div().flex_1().min_h_0().child(body))
    }
}

// ---------- code ----------

pub struct CodeViewer {
    path: PathBuf,
    editor: Entity<EditorState>,
    language: &'static str,
    lines: usize,
    wrap: bool,
    compact: bool,
    /// The other places the selected word turns up.
    marks: RangeDecorationCollection,
    marked: String,
    found: (usize, usize),
}

impl CodeViewer {
    fn new(path: PathBuf, compact: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let language = language(&path).unwrap_or("text");
        let text = if WORDY.contains(&&*extension(&path)) {
            document_text(&path)
        } else {
            std::fs::read(&path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_else(|e| e.to_string())
        };
        let lines = text.lines().count();
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(!compact)
                .folding(!compact)
                .searchable(true)
                .soft_wrap(compact || language == "text")
                .default_value(text)
        });
        let marks = editor.update(cx, |e, cx| e.create_range_decorations_collection(Vec::new(), cx));
        cx.observe(&editor, |v, editor, cx| v.mark(&editor, cx)).detach();
        Self { path, editor, language, lines, wrap: compact || language == "text", compact, marks, marked: String::new(), found: (0, 0) }
    }

    fn mark(&mut self, editor: &Entity<EditorState>, cx: &mut Context<Self>) {
        let selected = editor.read(cx).selected_value().to_string();
        if selected == self.marked {
            return;
        }
        let found = crate::word_marks::find(&editor.read(cx).value(), &selected);
        self.marked = selected;
        let same = found.iter().filter(|(_, exact)| *exact).count();
        self.found = (same, found.len() - same);
        // amber for the same word, a fainter blue for its family
        let marks = found
            .into_iter()
            .map(|(range, exact)| {
                let color = if exact { hsla(0.11, 0.55, 0.5, 0.32) } else { hsla(0.55, 0.4, 0.5, 0.22) };
                RangeDecoration::new(range).with_style(RangeDecorationStyle::Fill).with_color(color)
            })
            .collect();
        self.marks.set(marks, cx);
        cx.notify();
    }
}

impl Render for CodeViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let bar = h_flex()
            .flex_wrap()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(p.divider)
            .child(button("code-find", tx("Bul ⌘F", "Find ⌘F"), false, &p).on_click(cx.listener(|v, _, window, cx| {
                let focus = v.editor.read(cx).focus_handle(cx);
                focus.focus(window, cx);
                window.dispatch_action(Box::new(Search), cx);
            })))
            .child(button("code-wrap", tx("Satır kaydır", "Wrap"), self.wrap, &p).on_click(cx.listener(|v, _, window, cx| {
                v.wrap = !v.wrap;
                let wrap = v.wrap;
                v.editor.update(cx, |e, cx| e.set_soft_wrap(wrap, window, cx));
            })))
            .child(button("code-copy", tx("Tümünü kopyala", "Copy all"), false, &p).on_click(cx.listener(|v, _, _, cx| {
                let text = v.editor.read(cx).value().to_string();
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            })))
            .child(button("code-open", tx("Uygulamada aç", "Open in app"), false, &p).on_click(cx.listener(|v, _, _, _| open_outside(v.path.clone()))))
            .child(div().flex_1())
            .child(div().text_xs().text_color(p.text_tertiary).child(match self.found {
                (0, 0) => format!("{} · {} {}", self.language, self.lines, tx("satır", "lines")),
                (same, family) => format!("{same} {} · {family} {}", tx("aynı", "same"), tx("benzer", "similar")),
            }));
        v_flex()
            .size_full()
            .child(bar)
            .child(div().flex_1().min_h_0().font_family("Menlo").when(self.compact, |d| d.text_xs()).child(Editor::new(&self.editor).readonly(true).bordered(false).h(relative(1.))))
    }
}

fn document_text(path: &Path) -> String {
    let out = std::process::Command::new("/usr/bin/textutil").args(["-convert", "txt", "-stdout"]).arg(path).output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
        _ => tx("Bu belge okunamadı", "This document could not be read").to_string(),
    }
}

// ---------- tables ----------

const MAX_ROWS: usize = 20_000;
const MAX_COLUMNS: usize = 60;

pub struct TableViewer {
    path: PathBuf,
    rows: Arc<Vec<Vec<SharedString>>>,
    /// Width of each column in pixels, from its longest text.
    widths: Arc<Vec<f32>>,
}

/// Comma (or tab) separated values, with quoted fields that may hold separators, quotes and
/// line breaks.
fn parse_table(text: &str, separator: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let (mut row, mut field, mut quoted) = (Vec::new(), String::new(), false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' if quoted => quoted = false,
            '"' if field.is_empty() => quoted = true,
            c if c == separator && !quoted => row.push(std::mem::take(&mut field)),
            '\r' if !quoted => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                if rows.len() >= MAX_ROWS {
                    return rows;
                }
            }
            c => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

impl TableViewer {
    fn new(path: PathBuf) -> Self {
        let text = std::fs::read(&path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let rows = parse_table(&text, if extension(&path) == "tsv" { '\t' } else { ',' });
        let columns = rows.iter().map(Vec::len).max().unwrap_or(0).min(MAX_COLUMNS);
        let widths = (0..columns)
            .map(|c| rows.iter().take(500).filter_map(|r| r.get(c)).map(|f| f.chars().count()).max().unwrap_or(0).clamp(4, 48) as f32 * 7.5 + 16.)
            .collect();
        let rows = rows.into_iter().map(|r| r.into_iter().take(MAX_COLUMNS).map(|f| SharedString::from(f.replace('\n', " "))).collect()).collect();
        Self { path, rows: Arc::new(rows), widths: Arc::new(widths) }
    }
}

impl Render for TableViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let (rows, widths) = (self.rows.clone(), self.widths.clone());
        let total: f32 = widths.iter().sum::<f32>() + 56.;
        let (divider, head, faint) = (p.divider, p.selection, p.text_tertiary);
        let bar = h_flex()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(p.divider)
            .child(div().flex_1().text_xs().text_color(p.text_tertiary).child(format!("{} {} · {} {}", rows.len(), tx("satır", "rows"), widths.len(), tx("sütun", "columns"))))
            .child(button("table-open", tx("Uygulamada aç", "Open in app"), false, &p).on_click(cx.listener(|v, _, _, _| open_outside(v.path.clone()))));
        let list = uniform_list("table-rows", rows.len(), move |range, _, _| {
            range
                .map(|i| {
                    let mut line = h_flex().w(px(total)).h(px(22.)).border_b_1().border_color(divider).text_xs().when(i == 0, |d| d.bg(head).font_weight(FontWeight::SEMIBOLD));
                    line = line.child(div().w(px(56.)).flex_shrink_0().px_2().text_color(faint).child((i + 1).to_string()));
                    for (c, w) in widths.iter().enumerate() {
                        line = line.child(div().w(px(*w)).flex_shrink_0().px_2().overflow_hidden().whitespace_nowrap().text_ellipsis().child(rows[i].get(c).cloned().unwrap_or_default()));
                    }
                    line
                })
                .collect()
        })
        .h_full()
        .w(px(total));
        v_flex().size_full().child(bar).child(div().id("table-across").flex_1().min_h_0().overflow_x_scroll().child(list))
    }
}

// ---------- 3D ----------

pub struct ModelViewer {
    path: PathBuf,
    mesh: Option<Arc<Mesh>>,
    failed: bool,
    view: View,
    image: Option<Arc<RenderImage>>,
    area: Size<Pixels>,
    scale: f32,
    busy: bool,
    stale: bool,
    /// Where the drag that is turning or moving the model last was.
    from: Option<Point<Pixels>>,
    spin: Option<Task<()>>,
    /// The light going round.
    orbit: Option<Task<()>>,
    /// Dragging aims the light rather than turning the model.
    aiming: bool,
    /// Which row of controls is out: 0 what is shown, 1 studio and light, 2 camera.
    tab: u8,
    compact: bool,
}

impl ModelViewer {
    pub fn new(path: PathBuf, compact: bool, cx: &mut Context<Self>) -> Self {
        let at = path.clone();
        cx.spawn(async move |this, cx| {
            let mesh = cx.background_spawn(async move { models::load(&at).map(Arc::new) }).await;
            let _ = this.update(cx, |v, cx| {
                v.failed = mesh.is_none();
                v.mesh = mesh;
                v.redraw(cx);
                cx.notify();
            });
        })
        .detach();
        cx.on_release(|v, cx| {
            if let Some(image) = v.image.take() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        Self { path, mesh: None, failed: false, view: View { shadows: true, ..Default::default() }, image: None, area: size(px(400.), px(300.)), scale: 2., busy: false, stale: false, from: None, spin: None, orbit: None, aiming: false, tab: 0, compact }
    }

    /// Draws off the UI thread; a change while a drawing is being made asks for one more.
    fn redraw(&mut self, cx: &mut Context<Self>) {
        let Some(mesh) = self.mesh.clone() else { return };
        if self.busy {
            self.stale = true;
            return;
        }
        self.busy = true;
        self.stale = false;
        let view = self.view;
        let (w, h) = (f32::from(self.area.width) * self.scale, f32::from(self.area.height) * self.scale);
        // (a very large view is drawn smaller and stretched, so turning stays smooth)
        let fit = (1600. / w.max(h)).min(1.);
        let (w, h) = ((w * fit).max(16.) as u32, (h * fit).max(16.) as u32);
        cx.spawn(async move |this, cx| {
            let image = cx.background_spawn(async move { picture(&mesh, &view, w, h) }).await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                if let Some(old) = std::mem::replace(&mut v.image, image) {
                    cx.drop_image(old, None);
                }
                if v.stale {
                    v.redraw(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn change(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut View)) {
        f(&mut self.view);
        self.redraw(cx);
        cx.notify();
    }

    fn toggle_orbit(&mut self, cx: &mut Context<Self>) {
        self.orbit = match self.orbit {
            Some(_) => None,
            None => Some(cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(std::time::Duration::from_millis(50)).await;
                let go = this.update(cx, |v, cx| {
                    v.change(cx, |view| {
                        view.light[0] += 0.06;
                        view.light_on = true;
                    })
                });
                if go.is_err() {
                    return;
                }
            })),
        };
        cx.notify();
    }

    /// The light moved by so many radians round and up.
    fn aim(&mut self, round: f32, up: f32, cx: &mut Context<Self>) {
        self.change(cx, |v| {
            v.light = [v.light[0] + round, (v.light[1] + up).clamp(-1.2, 1.5)];
            v.light_on = true;
        });
    }

    fn toggle_spin(&mut self, cx: &mut Context<Self>) {
        self.spin = match self.spin {
            Some(_) => None,
            None => Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(std::time::Duration::from_millis(40)).await;
                    if this.update(cx, |v, cx| v.change(cx, |view| view.yaw += 0.03)).is_err() {
                        return;
                    }
                }
            })),
        };
        cx.notify();
    }
}

pub(crate) fn picture(mesh: &Mesh, view: &View, w: u32, h: u32) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(w, h, models::render(mesh, view, w, h))?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

impl Render for ModelViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        self.scale = window.scale_factor();
        let v = self.view;
        let shade = |id, label: &'static str, s: Shading, cx: &mut Context<Self>| {
            button(id, label, v.shading == s, &p).on_click(cx.listener(move |m, _, _, cx| m.change(cx, |view| view.shading = s)))
        };
        let look = |id, label: &'static str, yaw: f32, pitch: f32, cx: &mut Context<Self>| {
            button(id, label, false, &p).on_click(cx.listener(move |m, _, _, cx| {
                m.change(cx, |view| {
                    view.yaw = yaw;
                    view.pitch = pitch;
                    view.pan = [0., 0.];
                    view.zoom = 1.;
                })
            }))
        };
        use std::f32::consts::{FRAC_PI_2, PI};
        let tab = |id, label: &'static str, n: u8, cx: &mut Context<Self>| {
            button(id, label, self.tab == n, &p).on_click(cx.listener(move |m, _, _, cx| {
                m.tab = n;
                cx.notify();
            }))
        };
        let set = |id, label: &'static str, s: Studio, cx: &mut Context<Self>| {
            button(id, label, v.studio == s, &p).on_click(cx.listener(move |m, _, _, cx| m.change(cx, |view| view.studio = s)))
        };
        let nudge = |id, label: &'static str, round: f32, up: f32, cx: &mut Context<Self>| {
            button(id, label, false, &p).on_click(cx.listener(move |m, _, _, cx| m.aim(round, up, cx)))
        };
        let row = || h_flex().flex_wrap().gap_1().px_2().py_1();
        let tabs = row()
            .child(tab("t-show", tx("Görünüm", "Material"), 0, cx))
            .child(tab("t-light", tx("Stüdyo ve ışık", "Studio & light"), 1, cx))
            .child(tab("t-camera", tx("Kamera", "Camera"), 2, cx))
            .child(div().flex_1())
            .child(button("m-open", tx("Uygulamada aç", "Open in app"), false, &p).on_click(cx.listener(|m, _, _, _| open_outside(m.path.clone()))));
        let controls = match self.tab {
            0 => row()
                .child(shade("m-textured", tx("PBR", "PBR"), Shading::Textured, cx))
                .child(shade("m-albedo", tx("Taban rengi", "Base colour"), Shading::Albedo, cx))
                .child(shade("m-rough", tx("Pürüzlülük", "Roughness"), Shading::Roughness, cx))
                .child(shade("m-metal", tx("Metaliklik", "Metallic"), Shading::Metallic, cx))
                .child(shade("m-ao", tx("Örtülme", "Occlusion"), Shading::Occlusion, cx))
                .child(shade("m-glow", tx("Işıma", "Emission"), Shading::Emission, cx))
                .child(shade("m-solid", tx("Katı", "Solid"), Shading::Solid, cx))
                .child(shade("m-wire", tx("Tel kafes", "Wireframe"), Shading::Wire, cx))
                .child(shade("m-both", tx("Katı + tel", "Solid + wire"), Shading::SolidWire, cx))
                .child(shade("m-normals", tx("Normaller", "Normals"), Shading::Normals, cx))
                .child(shade("m-facing", tx("Yüz yönü", "Face direction"), Shading::Facing, cx)),
            1 => row()
                .child(set("s-plain", tx("Sade", "Plain"), Studio::Plain, cx))
                .child(set("s-soft", tx("Stüdyo", "Softbox"), Studio::Softbox, cx))
                .child(set("s-sunset", tx("Gün batımı", "Sunset"), Studio::Sunset, cx))
                .child(set("s-night", tx("Gece", "Night"), Studio::Night, cx))
                .child(set("s-day", tx("Gün ışığı", "Daylight"), Studio::Daylight, cx))
                .child(button("l-on", tx("Işık", "Light"), v.light_on, &p).on_click(cx.listener(|m, _, _, cx| m.change(cx, |view| view.light_on = !view.light_on))))
                .child(button("l-shadow", tx("Gölgeler", "Shadows"), v.shadows, &p).on_click(cx.listener(|m, _, _, cx| m.change(cx, |view| view.shadows = !view.shadows))))
                .child(button("l-aim", tx("Işığı sürükle", "Drag light"), self.aiming, &p).on_click(cx.listener(|m, _, _, cx| {
                    m.aiming = !m.aiming;
                    cx.notify();
                })))
                .child(button("l-orbit", tx("Işığı döndür", "Orbit light"), self.orbit.is_some(), &p).on_click(cx.listener(|m, _, _, cx| m.toggle_orbit(cx))))
                .child(nudge("l-left", "◀", -0.35, 0., cx))
                .child(nudge("l-right", "▶", 0.35, 0., cx))
                .child(nudge("l-up", "▲", 0., 0.25, cx))
                .child(nudge("l-down", "▼", 0., -0.25, cx)),
            _ => row()
                .child(button("m-grid", tx("Izgara", "Grid"), v.grid, &p).on_click(cx.listener(|m, _, _, cx| m.change(cx, |view| view.grid = !view.grid))))
                .child(button("m-persp", tx("Perspektif", "Perspective"), v.perspective, &p).on_click(cx.listener(|m, _, _, cx| m.change(cx, |view| view.perspective = !view.perspective))))
                .child(button("m-spin", tx("Döndür", "Turntable"), self.spin.is_some(), &p).on_click(cx.listener(|m, _, _, cx| m.toggle_spin(cx))))
                .child(look("m-front", tx("Ön", "Front"), 0., 0., cx))
                .child(look("m-back", tx("Arka", "Back"), PI, 0., cx))
                .child(look("m-side", tx("Yan", "Side"), -FRAC_PI_2, 0., cx))
                .child(look("m-top", tx("Üst", "Top"), 0., FRAC_PI_2, cx))
                .child(look("m-reset", tx("Sıfırla", "Reset"), 0.6, 0.4, cx)),
        };
        let bar = v_flex().border_b_1().border_color(p.divider).child(tabs).child(controls);

        let stats = self.mesh.as_ref().map(|m| {
            let i = m.info;
            let [x, y, z] = i.size;
            if matches!(&*extension(&self.path), "unity" | "prefab") {
                let mut s = format!("{} {} · {} {}\n{x:.2} × {y:.2} × {z:.2} m", m.tris.len(), tx("üçgen", "triangles"), i.meshes, tx("ağ", "meshes"));
                if i.missing > 0 {
                    s += &format!(" · {} {}", i.missing, tx("eksik", "not found"));
                }
                if i.partial {
                    s += tx(" · yalnız bir kısmı", " · only part shown");
                }
                return s;
            }
            format!(
                "{} {} · {} {} · {} {} · {} {} · {} {}\n{x:.2} × {y:.2} × {z:.2}",
                m.tris.len(),
                tx("üçgen", "triangles"),
                i.meshes,
                tx("ağ", "meshes"),
                i.materials,
                tx("malzeme", "materials"),
                i.bones,
                tx("kemik", "bones"),
                i.animations,
                tx("animasyon", "animations"),
            )
        });
        let note = if self.failed {
            Some(tx("Çizilecek bir ağ bulunamadı ya da dosya okunamadı (Git LFS dosyaları indirilmemiş olabilir)", "No mesh to draw, or the file could not be read (Git LFS files may not be downloaded)"))
        } else if self.image.is_none() {
            Some(tx("Model yükleniyor…", "Loading model…"))
        } else {
            None
        };
        let this = cx.entity();
        let probe = canvas(
            move |bounds, window, cx| {
                let changed = this.update(cx, |m, cx| {
                    let changed = m.area != bounds.size;
                    if changed {
                        m.area = bounds.size;
                        m.redraw(cx);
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
        let stage = div()
            .id("model-stage")
            .relative()
            .flex_1()
            .min_h_0()
            .cursor_grab()
            .child(probe)
            .when_some(self.image.clone(), |d, image| d.child(img(image).size_full().object_fit(ObjectFit::Contain)))
            .when_some(note, |d, note| d.child(div().absolute().size_full().flex().items_center().justify_center().text_color(p.text_tertiary).child(note)))
            .when_some(stats, |d, s| d.child(div().absolute().left_2().bottom_1().text_xs().text_color(p.text_secondary).child(s)))
            // drag turns, Shift-drag or right-drag moves, ⌥-drag aims the light, the wheel zooms
            .on_mouse_down(MouseButton::Left, cx.listener(|m, ev: &MouseDownEvent, _, _| m.from = Some(ev.position)))
            .on_mouse_down(MouseButton::Right, cx.listener(|m, ev: &MouseDownEvent, _, _| m.from = Some(ev.position)))
            .on_mouse_move(cx.listener(|m, ev: &MouseMoveEvent, _, cx| {
                let (Some(from), Some(held)) = (m.from, ev.pressed_button) else {
                    m.from = None;
                    return;
                };
                let by = ev.position - from;
                let (dx, dy) = (f32::from(by.x), f32::from(by.y));
                m.from = Some(ev.position);
                let short = f32::from(m.area.width).min(f32::from(m.area.height)).max(1.);
                if ev.modifiers.alt || (m.aiming && held == MouseButton::Left && !ev.modifiers.shift) {
                    m.aim(dx * 0.012, -dy * 0.01, cx);
                } else if held == MouseButton::Right || ev.modifiers.shift {
                    m.change(cx, |v| v.pan = [v.pan[0] + dx / short, v.pan[1] + dy / short]);
                } else {
                    m.change(cx, |v| {
                        v.yaw += dx * 0.01;
                        v.pitch = (v.pitch + dy * 0.01).clamp(-FRAC_PI_2, FRAC_PI_2);
                    });
                }
            }))
            .on_scroll_wheel(cx.listener(|m, ev: &ScrollWheelEvent, _, cx| {
                let by = f32::from(ev.delta.pixel_delta(px(16.)).y);
                cx.stop_propagation();
                m.change(cx, |v| v.zoom = (v.zoom * (by * 0.005).exp()).clamp(0.2, 20.));
            }));
        v_flex().size_full().when(!self.compact, |d| d.bg(p.window_bg)).child(bar).child(stage)
    }
}
