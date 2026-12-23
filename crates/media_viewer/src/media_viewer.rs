//! A modal that shows images and plays videos, for media an agent points at
//! with a link or sends as a file.

#[cfg(target_os = "windows")]
mod windows_media;

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use gpui::{
    Asset, Bounds, DismissEvent, EventEmitter, FocusHandle, Focusable, Image, ImageCacheError,
    ImageSource, Img, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit, Point,
    RenderImage, ScrollEvent, Stateful, StyledImage, Task, canvas, img,
};
use ui::{Tooltip, prelude::*};
use workspace::{ModalView, Workspace};

#[cfg(target_os = "windows")]
use windows_media::{VideoFrame, VideoPlayback};

const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "ico", "svg",
];
const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "webm", "mkv", "avi", "wmv", "mpg", "mpeg", "3gp", "ts", "mts",
];
const MIN_ZOOM: f32 = 1.0;
const MAX_ZOOM: f32 = 16.0;
const ZOOM_STEP: f32 = 1.25;
const SEEK_STEP_SECONDS: f64 = 5.0;
#[cfg(target_os = "windows")]
const THUMBNAIL_SIZE: u32 = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
}

/// The kind of media a file holds, judged by its extension.
pub fn media_kind(path: &Path) -> Option<MediaKind> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    if IMAGE_EXTENSIONS.contains(&extension.as_str()) {
        Some(MediaKind::Image)
    } else if VIDEO_EXTENSIONS.contains(&extension.as_str()) {
        Some(MediaKind::Video)
    } else {
        None
    }
}

/// The existing local media file a link points at, if any.
///
/// Agents write local paths in many shapes: `file://` URLs, Windows paths with
/// either slash, MSYS paths like `/c/Users/...`, `~/...`, percent-escaped
/// spaces, and paths relative to a project root, so each of those is tried.
pub fn local_media_path(link: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    let link = link.trim();
    let link = link
        .strip_prefix('`')
        .and_then(|link| link.strip_suffix('`'))
        .unwrap_or(link);
    let link = link
        .strip_prefix('<')
        .and_then(|link| link.strip_suffix('>'))
        .unwrap_or(link);
    if link.is_empty() {
        return None;
    }

    let mut texts = Vec::new();
    if link
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
    {
        if let Ok(url) = url::Url::parse(link)
            && let Ok(path) = url.to_file_path()
            && let Some(path) = path.to_str()
        {
            texts.push(path.to_string());
        }
    } else if link.contains("://") {
        return None;
    } else {
        texts.push(link.to_string());
        if let Ok(decoded) = percent_encoding::percent_decode_str(link).decode_utf8()
            && decoded != link
        {
            texts.push(decoded.into_owned());
        }
    }
    // A `#fragment` or `:line` suffix on a path means nothing for media.
    for text in texts.clone() {
        if let Some((path, _)) = text.rsplit_once('#') {
            texts.push(path.to_string());
        }
    }

    texts
        .iter()
        .flat_map(|text| candidate_paths(text, roots))
        .find(|path| media_kind(path).is_some() && path.is_file())
}

fn candidate_paths(text: &str, roots: &[PathBuf]) -> Vec<PathBuf> {
    if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
        return vec![util::paths::home_dir().join(rest)];
    }
    if cfg!(target_os = "windows")
        && let Some(path) = msys_drive_path(text)
    {
        return vec![path];
    }
    let path = Path::new(text);
    if path.is_absolute() {
        return vec![path.to_path_buf()];
    }
    let relative = text
        .strip_prefix("./")
        .or_else(|| text.strip_prefix(".\\"))
        .unwrap_or(text);
    roots.iter().map(|root| root.join(relative)).collect()
}

/// `/c/Users/me/a.png` as Git Bash writes it, as `C:/Users/me/a.png`.
fn msys_drive_path(text: &str) -> Option<PathBuf> {
    let rest = text.strip_prefix('/')?;
    let mut characters = rest.chars();
    let drive = characters.next()?;
    if !drive.is_ascii_alphabetic() {
        return None;
    }
    let after_drive = characters.as_str();
    if !(after_drive.is_empty() || after_drive.starts_with('/')) {
        return None;
    }
    Some(PathBuf::from(format!(
        "{}:/{}",
        drive.to_ascii_uppercase(),
        after_drive.trim_start_matches('/')
    )))
}

/// Something the viewer can show.
#[derive(Clone)]
pub enum MediaSource {
    Path(PathBuf),
    /// Image data an agent sent inline, without a file.
    Image(Arc<Image>),
}

impl MediaSource {
    fn kind(&self) -> MediaKind {
        match self {
            MediaSource::Path(path) => media_kind(path).unwrap_or(MediaKind::Image),
            MediaSource::Image(_) => MediaKind::Image,
        }
    }

    fn path(&self) -> Option<&Path> {
        match self {
            MediaSource::Path(path) => Some(path),
            MediaSource::Image(_) => None,
        }
    }

    fn title(&self) -> SharedString {
        match self {
            MediaSource::Path(path) => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned())
                .into(),
            MediaSource::Image(_) => "Image".into(),
        }
    }

    fn image_source(&self) -> ImageSource {
        match self {
            MediaSource::Path(path) => ImageSource::from(path.clone()),
            MediaSource::Image(image) => ImageSource::from(image.clone()),
        }
    }
}

/// Opens the viewer on `items[index]`; the others can be stepped through.
pub fn open(
    workspace: &mut Workspace,
    items: Vec<MediaSource>,
    index: usize,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if items.is_empty() {
        return;
    }
    let index = index.min(items.len() - 1);
    workspace.toggle_modal(window, cx, move |window, cx| {
        MediaViewer::new(items, index, window, cx)
    });
}

/// Explorer's thumbnail of a video, loaded in the background.
pub fn video_thumbnail_source(path: PathBuf) -> ImageSource {
    ImageSource::Custom(Arc::new(move |window, cx| {
        window.use_asset::<VideoThumbnail>(&path, cx)
    }))
}

enum VideoThumbnail {}

impl Asset for VideoThumbnail {
    type Source = PathBuf;
    type Output = Result<Arc<RenderImage>, ImageCacheError>;

    fn load(
        path: Self::Source,
        _cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        async move {
            #[cfg(target_os = "windows")]
            {
                let frame = windows_media::video_thumbnail(path, THUMBNAIL_SIZE)
                    .await
                    .map_err(|error| ImageCacheError::Other(Arc::new(error)))?;
                render_image(frame).map_err(|error| ImageCacheError::Other(Arc::new(error)))
            }
            #[cfg(not(target_os = "windows"))]
            {
                Err(ImageCacheError::Other(Arc::new(anyhow::anyhow!(
                    "no video thumbnails for {path:?} on this platform"
                ))))
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn render_image(frame: VideoFrame) -> anyhow::Result<Arc<RenderImage>> {
    use anyhow::Context as _;
    // `RenderImage` holds BGRA pixels; the buffer type is only a container.
    let buffer = image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra)
        .context("video frame has the wrong size")?;
    Ok(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// A video's preview card: its whole thumbnail, as tall as the card and as
/// wide as the video's shape makes it, under a play button.
fn video_card(
    container: Stateful<Div>,
    thumbnail: impl Into<ImageSource>,
    name: SharedString,
) -> Stateful<Div> {
    let placeholder = || div().w_80().h_full().into_any_element();
    container
        .flex()
        .justify_center()
        .min_w_32()
        .bg(gpui::black())
        .child(
            img(thumbnail)
                .h_56()
                .max_w_96()
                .object_fit(ObjectFit::Contain)
                .with_loading(placeholder)
                .with_fallback(placeholder),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .size_12()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(gpui::black().opacity(0.6))
                        .child(
                            Icon::new(IconName::PlayFilled)
                                .size(IconSize::Medium)
                                .color(Color::Custom(gpui::white())),
                        ),
                ),
        )
        .child(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .px_2()
                .py_1()
                .bg(gpui::black().opacity(0.6))
                .child(
                    Label::new(name)
                        .size(LabelSize::XSmall)
                        .color(Color::Custom(gpui::white()))
                        .truncate(),
                ),
        )
}

/// A clickable inline preview of a media file: the image itself, or a
/// video's thumbnail under a play button.
pub fn media_preview(id: impl Into<ElementId>, path: &Path, cx: &App) -> Stateful<Div> {
    let colors = cx.theme().colors();
    let name: SharedString = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
        .into();
    let container = div()
        .id(id)
        .relative()
        .flex_none()
        .max_w_96()
        .overflow_hidden()
        .rounded_md()
        .border_1()
        .border_color(colors.border_variant)
        .cursor_pointer()
        .tooltip(Tooltip::text(format!("Open {name}")));

    match media_kind(path) {
        Some(MediaKind::Video) => {
            video_card(container, video_thumbnail_source(path.to_path_buf()), name)
        }
        _ => container.child(
            img(path.to_path_buf())
                .max_w_96()
                .max_h_96()
                .object_fit(ObjectFit::ScaleDown)
                .with_fallback(move || {
                    h_flex()
                        .p_2()
                        .gap_1()
                        .child(Icon::new(IconName::Image).color(Color::Muted))
                        .child(Label::new(name.clone()).color(Color::Muted))
                        .into_any_element()
                }),
        ),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slider {
    Seek,
    Volume,
}

struct ImageDrag {
    mouse_start: Point<Pixels>,
    pan_start: Point<Pixels>,
}

pub struct MediaViewer {
    items: Vec<MediaSource>,
    index: usize,
    focus_handle: FocusHandle,
    body_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    zoom: f32,
    pan: Point<Pixels>,
    image_drag: Option<ImageDrag>,
    video: Option<VideoView>,
}

impl MediaViewer {
    fn new(
        items: Vec<MediaSource>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release_in(window, |this, window, _cx| {
            if let Some(video) = this.video.take() {
                video.release_frames(window);
            }
        })
        .detach();
        let mut this = Self {
            items,
            index,
            focus_handle: cx.focus_handle(),
            body_bounds: Rc::default(),
            zoom: MIN_ZOOM,
            pan: Point::default(),
            image_drag: None,
            video: None,
        };
        this.show(index, window, cx);
        this
    }

    fn current(&self) -> Option<&MediaSource> {
        self.items.get(self.index)
    }

    fn show(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(index).cloned() else {
            return;
        };
        self.index = index;
        self.reset_zoom();
        if let Some(video) = self.video.take() {
            video.release_frames(window);
        }
        if item.kind() == MediaKind::Video
            && let Some(path) = item.path()
        {
            self.video = Some(VideoView::new(path.to_path_buf(), window, cx));
        }
        cx.notify();
    }

    fn step(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.items.len() as isize;
        if count < 2 {
            return;
        }
        let index = (self.index as isize + delta).rem_euclid(count) as usize;
        self.show(index, window, cx);
    }

    fn reset_zoom(&mut self) {
        self.zoom = MIN_ZOOM;
        self.pan = Point::default();
        self.image_drag = None;
    }

    /// Zooms by `factor`, keeping the image point under `anchor` (window
    /// coordinates) in place; without an anchor, the center stays.
    fn zoom_by(&mut self, factor: f32, anchor: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if zoom == MIN_ZOOM {
            self.reset_zoom();
        } else if let Some(bounds) = self.body_bounds.get() {
            let center = bounds.center();
            let anchor = anchor.unwrap_or(center);
            let ratio = zoom / self.zoom;
            let offset = anchor - center;
            self.pan = offset - (offset - self.pan) * ratio;
            self.zoom = zoom;
        } else {
            self.zoom = zoom;
        }
        cx.notify();
    }

    fn dismiss(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = &keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
            return;
        }
        let is_video = self.video.is_some();
        match keystroke.key.as_str() {
            "left" if is_video => self.seek_relative(-SEEK_STEP_SECONDS, cx),
            "right" if is_video => self.seek_relative(SEEK_STEP_SECONDS, cx),
            "left" => self.step(-1, window, cx),
            "right" => self.step(1, window, cx),
            "pageup" => self.step(-1, window, cx),
            "pagedown" => self.step(1, window, cx),
            "space" if is_video => self.toggle_playback(cx),
            "m" if is_video => self.toggle_muted(cx),
            "+" | "=" if !is_video => self.zoom_by(ZOOM_STEP, None, cx),
            "-" if !is_video => self.zoom_by(1.0 / ZOOM_STEP, None, cx),
            "0" if !is_video => {
                self.reset_zoom();
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        if let Some(video) = &self.video {
            video.toggle_playback();
            cx.notify();
        }
    }

    fn toggle_muted(&mut self, cx: &mut Context<Self>) {
        if let Some(video) = &mut self.video {
            video.toggle_muted();
            cx.notify();
        }
    }

    fn seek_relative(&mut self, seconds: f64, cx: &mut Context<Self>) {
        if let Some(video) = &mut self.video {
            video.seek_to(video.status.position + seconds);
            cx.notify();
        }
    }

    fn update_slider(&mut self, slider: Slider, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(video) = &mut self.video else {
            return;
        };
        let bounds = match slider {
            Slider::Seek => video.seek_bar_bounds.get(),
            Slider::Volume => video.volume_bar_bounds.get(),
        };
        let Some(bounds) = bounds else {
            return;
        };
        let fraction =
            ((position.x - bounds.left()) / bounds.size.width.max(px(1.))).clamp(0.0, 1.0);
        match slider {
            Slider::Seek => {
                if let Some(duration) = video.status.duration {
                    video.seek_to(duration * f64::from(fraction));
                }
            }
            Slider::Volume => video.set_volume(f64::from(fraction)),
        }
        cx.notify();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let item = self.current();
        let title = item.map(MediaSource::title).unwrap_or_default();
        let path = item.and_then(MediaSource::path).map(Path::to_path_buf);
        let is_image = item.is_some_and(|item| item.kind() == MediaKind::Image);
        let has_many = self.items.len() > 1;

        h_flex()
            .w_full()
            .flex_none()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                Icon::new(if is_image {
                    IconName::Image
                } else {
                    IconName::PlayOutlined
                })
                .size(IconSize::Small)
                .color(Color::Muted),
            )
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .gap_2()
                    .child(Label::new(title).truncate())
                    .when(has_many, |this| {
                        this.child(
                            Label::new(format!("{} / {}", self.index + 1, self.items.len()))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    }),
            )
            .when(has_many, |this| {
                this.child(
                    IconButton::new("media-previous", IconName::ChevronLeft)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text("Previous"))
                        .on_click(cx.listener(|this, _, window, cx| this.step(-1, window, cx))),
                )
                .child(
                    IconButton::new("media-next", IconName::ChevronRight)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text("Next"))
                        .on_click(cx.listener(|this, _, window, cx| this.step(1, window, cx))),
                )
            })
            .when(is_image, |this| {
                this.child(
                    IconButton::new("media-zoom-out", IconName::Dash)
                        .icon_size(IconSize::Small)
                        .disabled(self.zoom <= MIN_ZOOM)
                        .tooltip(Tooltip::text("Zoom Out"))
                        .on_click(
                            cx.listener(|this, _, _, cx| this.zoom_by(1.0 / ZOOM_STEP, None, cx)),
                        ),
                )
                .child(
                    Button::new("media-zoom-reset", format!("{:.0}%", self.zoom * 100.0))
                        .label_size(LabelSize::Small)
                        .tooltip(Tooltip::text("Fit to Window"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.reset_zoom();
                            cx.notify();
                        })),
                )
                .child(
                    IconButton::new("media-zoom-in", IconName::Plus)
                        .icon_size(IconSize::Small)
                        .disabled(self.zoom >= MAX_ZOOM)
                        .tooltip(Tooltip::text("Zoom In"))
                        .on_click(cx.listener(|this, _, _, cx| this.zoom_by(ZOOM_STEP, None, cx))),
                )
            })
            .when_some(path, |this, path| {
                this.child(
                    IconButton::new("media-open-externally", IconName::ArrowUpRight)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text("Open with Default App"))
                        .on_click({
                            let path = path.clone();
                            move |_, _, cx| cx.open_with_system(&path)
                        }),
                )
                .child(
                    IconButton::new("media-reveal", IconName::FolderOpen)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text("Reveal in File Explorer"))
                        .on_click(move |_, _, cx| cx.reveal_path(&path)),
                )
            })
            .child(
                IconButton::new("media-close", IconName::Close)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Close"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
            )
    }

    fn render_image(&self, item: &MediaSource, cx: &mut Context<Self>) -> AnyElement {
        let source = item.image_source();
        let path = item.path().map(Path::to_path_buf);
        let fallback = move || render_failure("This image couldn't be loaded.", path.clone());
        let image = img(source).with_fallback(fallback).with_loading(|| {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(LoadingLabel::new("Loading").color(Color::Muted))
                .into_any_element()
        });
        let image = match self.body_bounds.get() {
            Some(bounds) if self.zoom > MIN_ZOOM => {
                let width = bounds.size.width * self.zoom;
                let height = bounds.size.height * self.zoom;
                let left = (bounds.size.width - width) / 2. + self.pan.x;
                let top = (bounds.size.height - height) / 2. + self.pan.y;
                image
                    .absolute()
                    .left(left)
                    .top(top)
                    .w(width)
                    .h(height)
                    .object_fit(ObjectFit::Contain)
            }
            _ => fit_to_area(image),
        };

        media_layer()
            .id("media-image")
            .overflow_hidden()
            .when(self.zoom > MIN_ZOOM, |this| {
                this.cursor(if self.image_drag.is_some() {
                    gpui::CursorStyle::ClosedHand
                } else {
                    gpui::CursorStyle::OpenHand
                })
            })
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                let delta = event.delta.pixel_delta(window.line_height()).y;
                if delta == px(0.) {
                    return;
                }
                let factor = if delta > px(0.) {
                    ZOOM_STEP
                } else {
                    1.0 / ZOOM_STEP
                };
                this.zoom_by(factor, Some(event.position), cx);
                cx.stop_propagation();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    if event.click_count == 2 {
                        if this.zoom > MIN_ZOOM {
                            this.reset_zoom();
                            cx.notify();
                        } else {
                            this.zoom_by(2.0, Some(event.position), cx);
                        }
                    } else if this.zoom > MIN_ZOOM {
                        this.image_drag = Some(ImageDrag {
                            mouse_start: event.position,
                            pan_start: this.pan,
                        });
                        cx.notify();
                    }
                }),
            )
            .child(image)
            .into_any_element()
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let body_bounds = self.body_bounds.clone();
        let content = if let Some(video) = self.video.as_mut() {
            video.render_frame(window, cx)
        } else if let Some(item) = self.current().cloned() {
            self.render_image(&item, cx)
        } else {
            div().into_any_element()
        };
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .bg(cx.theme().colors().editor_background)
            .child(
                canvas(
                    move |bounds, _, _| body_bounds.set(Some(bounds)),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(content)
            .into_any_element()
    }
}

fn render_failure(message: &'static str, path: Option<PathBuf>) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .child(Label::new(message).color(Color::Muted))
        .when_some(path, |this, path| {
            this.child(
                Button::new("media-failure-open", "Open with Default App")
                    .style(ButtonStyle::Outlined)
                    .on_click(move |_, _, cx| cx.open_with_system(&path)),
            )
        })
        .into_any_element()
}

impl EventEmitter<DismissEvent> for MediaViewer {}

impl ModalView for MediaViewer {
    fn fade_out_background(&self) -> bool {
        true
    }
}

impl Focusable for MediaViewer {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for MediaViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        // The modal layer puts modals 5rem below the top of the window.
        let top_offset = window.rem_size() * 5.;
        let width = (viewport.width * 0.92).min(px(1800.));
        let height = (viewport.height - top_offset - px(24.)).max(px(240.));

        if let Some(video) = &mut self.video
            && let Some(bounds) = self.body_bounds.get()
        {
            video.fit_output_to(bounds.size, window.scale_factor());
        }

        let controls = self
            .video
            .as_ref()
            .map(|video| video.render_controls(cx).into_any_element());

        v_flex()
            .key_context("MediaViewer")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::dismiss))
            .on_key_down(cx.listener(Self::handle_key))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                if let Some(drag) = &this.image_drag {
                    this.pan = drag.pan_start + (event.position - drag.mouse_start);
                    cx.notify();
                } else if let Some(slider) = this.video.as_ref().and_then(|video| video.dragging) {
                    this.update_slider(slider, event.position, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.image_drag = None;
                    if let Some(video) = &mut this.video {
                        video.dragging = None;
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.image_drag = None;
                    if let Some(video) = &mut this.video {
                        video.dragging = None;
                    }
                    cx.notify();
                }),
            )
            .w(width)
            .h(height)
            .elevation_3(cx)
            .overflow_hidden()
            .child(self.render_header(cx))
            .child(self.render_body(window, cx))
            .children(controls)
    }
}

/// What the UI shows of a video's playback.
#[derive(Default, Clone)]
struct VideoStatus {
    loaded: bool,
    duration: Option<f64>,
    position: f64,
    paused: bool,
    ended: bool,
    muted: bool,
    volume: f64,
    error: Option<SharedString>,
}

struct VideoView {
    path: PathBuf,
    #[cfg(target_os = "windows")]
    playback: Option<VideoPlayback>,
    status: VideoStatus,
    latest_frame: Option<Arc<RenderImage>>,
    current_rendered_frame: Option<Arc<RenderImage>>,
    previous_rendered_frame: Option<Arc<RenderImage>>,
    seek_bar_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    volume_bar_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    dragging: Option<Slider>,
    output_size: Option<(u32, u32)>,
    _updates: Task<()>,
}

impl VideoView {
    #[cfg(target_os = "windows")]
    fn new(path: PathBuf, window: &mut Window, cx: &mut Context<MediaViewer>) -> Self {
        let (changed, changes) = async_channel::bounded(1);
        let mut status = VideoStatus {
            volume: 1.0,
            paused: true,
            ..VideoStatus::default()
        };
        let playback = match VideoPlayback::start(path.clone(), changed) {
            Ok(playback) => Some(playback),
            Err(error) => {
                status.error = Some(format!("{error:#}").into());
                None
            }
        };
        let updates = cx.spawn_in(window, async move |this, cx| {
            while changes.recv().await.is_ok() {
                let updated = this.update(cx, |this, cx| {
                    if let Some(video) = &mut this.video {
                        video.pull_state();
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        Self {
            path,
            playback,
            status,
            latest_frame: None,
            current_rendered_frame: None,
            previous_rendered_frame: None,
            seek_bar_bounds: Rc::default(),
            volume_bar_bounds: Rc::default(),
            dragging: None,
            output_size: None,
            _updates: updates,
        }
    }

    #[cfg(not(target_os = "windows"))]
    fn new(path: PathBuf, _window: &mut Window, _cx: &mut Context<MediaViewer>) -> Self {
        Self {
            path,
            status: VideoStatus {
                error: Some("Video playback is only available on Windows.".into()),
                ..VideoStatus::default()
            },
            latest_frame: None,
            current_rendered_frame: None,
            previous_rendered_frame: None,
            seek_bar_bounds: Rc::default(),
            volume_bar_bounds: Rc::default(),
            dragging: None,
            output_size: None,
            _updates: Task::ready(()),
        }
    }

    #[cfg(target_os = "windows")]
    fn pull_state(&mut self) {
        let Some(playback) = &self.playback else {
            return;
        };
        let frame = {
            let mut state = playback.state().lock();
            self.status = VideoStatus {
                loaded: state.loaded,
                duration: state.duration,
                position: state.position,
                paused: state.paused,
                ended: state.ended,
                muted: state.muted,
                volume: state.volume,
                error: state.error.clone().map(SharedString::from),
            };
            state.frame.take()
        };
        if let Some(frame) = frame {
            match render_image(frame) {
                Ok(image) => self.latest_frame = Some(image),
                Err(error) => log::error!("failed to show a video frame: {error:#}"),
            }
        }
    }

    fn toggle_playback(&self) {
        #[cfg(target_os = "windows")]
        if let Some(playback) = &self.playback {
            if self.status.paused || self.status.ended {
                playback.play();
            } else {
                playback.pause();
            }
        }
    }

    fn toggle_muted(&mut self) {
        self.status.muted = !self.status.muted;
        #[cfg(target_os = "windows")]
        if let Some(playback) = &self.playback {
            playback.set_muted(self.status.muted);
        }
    }

    fn set_volume(&mut self, volume: f64) {
        self.status.volume = volume;
        #[cfg(target_os = "windows")]
        if let Some(playback) = &self.playback {
            playback.set_volume(volume);
            if self.status.muted && volume > 0.0 {
                self.status.muted = false;
                playback.set_muted(false);
            }
        }
    }

    fn seek_to(&mut self, seconds: f64) {
        let Some(duration) = self.status.duration else {
            return;
        };
        let seconds = seconds.clamp(0.0, duration);
        self.status.position = seconds;
        #[cfg(target_os = "windows")]
        if let Some(playback) = &self.playback {
            playback.seek(seconds);
        }
    }

    fn fit_output_to(&mut self, size: gpui::Size<Pixels>, scale_factor: f32) {
        let width = (f32::from(size.width) * scale_factor).round().max(1.) as u32;
        let height = (f32::from(size.height) * scale_factor).round().max(1.) as u32;
        if self.output_size == Some((width, height)) {
            return;
        }
        self.output_size = Some((width, height));
        #[cfg(target_os = "windows")]
        if let Some(playback) = &self.playback {
            playback.set_output_size(width, height);
        }
    }

    /// Drops the frames this view drew from the window's sprite atlas.
    fn release_frames(self, window: &mut Window) {
        let frames = [
            self.latest_frame,
            self.current_rendered_frame,
            self.previous_rendered_frame,
        ];
        let mut released = Vec::<Arc<RenderImage>>::new();
        for frame in frames.into_iter().flatten() {
            if released.iter().all(|other| other.id != frame.id) {
                if let Err(error) = window.drop_image(frame.clone()) {
                    log::error!("failed to drop a video frame: {error:#}");
                }
                released.push(frame);
            }
        }
    }

    fn render_frame(&mut self, window: &mut Window, cx: &mut Context<MediaViewer>) -> AnyElement {
        if let Some(error) = self.status.error.clone() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .px_4()
                .child(Label::new("This video couldn't be played.").color(Color::Muted))
                .child(Label::new(error).size(LabelSize::Small).color(Color::Muted))
                .child(
                    Button::new("media-failure-open", "Open with Default App")
                        .style(ButtonStyle::Outlined)
                        .on_click({
                            let path = self.path.clone();
                            move |_, _, cx| cx.open_with_system(&path)
                        }),
                )
                .into_any_element();
        }

        let Some(latest_frame) = self.latest_frame.clone() else {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::black())
                .child(LoadingLabel::new("Loading video").color(Color::Muted))
                .into_any_element();
        };

        // A frame may still be on screen until the next one is drawn, so a
        // frame is only dropped from the atlas two frames later.
        if let Some(current) = self.current_rendered_frame.take() {
            if let Some(previous) = self.previous_rendered_frame.take()
                && previous.id != current.id
                && previous.id != latest_frame.id
                && let Err(error) = window.drop_image(previous)
            {
                log::error!("failed to drop a video frame: {error:#}");
            }
            self.previous_rendered_frame = Some(current);
        }
        self.current_rendered_frame = Some(latest_frame.clone());

        media_layer()
            .id("media-video")
            .bg(gpui::black())
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| this.toggle_playback(cx)))
            .child(fit_to_area(img(latest_frame)))
            .into_any_element()
    }

    fn render_controls(&self, cx: &mut Context<MediaViewer>) -> impl IntoElement {
        let status = &self.status;
        let playing = !status.paused && !status.ended;
        let progress = match status.duration {
            Some(duration) if duration > 0.0 => (status.position / duration).clamp(0.0, 1.0),
            _ => 0.0,
        };
        let time = format!(
            "{} / {}",
            format_time(status.position),
            status
                .duration
                .map(format_time)
                .unwrap_or_else(|| "--:--".into())
        );
        let volume = if status.muted { 0.0 } else { status.volume };
        let enabled = status.loaded && status.error.is_none();

        h_flex()
            .w_full()
            .flex_none()
            .gap_2()
            .px_2()
            .py_1()
            .border_t_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                IconButton::new(
                    "media-play",
                    if playing {
                        IconName::DebugPause
                    } else {
                        IconName::PlayFilled
                    },
                )
                .icon_size(IconSize::Small)
                .disabled(!enabled)
                .tooltip(Tooltip::text(if playing { "Pause" } else { "Play" }))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_playback(cx))),
            )
            .child(
                Label::new(time)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .buffer_font(cx),
            )
            .child(render_slider(
                "media-seek",
                progress as f32,
                self.seek_bar_bounds.clone(),
                Slider::Seek,
                enabled,
                cx,
            ))
            .child(
                IconButton::new(
                    "media-mute",
                    if status.muted || status.volume == 0.0 {
                        IconName::AudioOff
                    } else {
                        IconName::AudioOn
                    },
                )
                .icon_size(IconSize::Small)
                .disabled(!enabled)
                .tooltip(Tooltip::text(if status.muted { "Unmute" } else { "Mute" }))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_muted(cx))),
            )
            .child(div().w_20().child(render_slider(
                "media-volume",
                volume as f32,
                self.volume_bar_bounds.clone(),
                Slider::Volume,
                enabled,
                cx,
            )))
    }
}

fn render_slider(
    id: &'static str,
    fraction: f32,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    slider: Slider,
    enabled: bool,
    cx: &mut Context<MediaViewer>,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    div()
        .id(id)
        .relative()
        .flex_1()
        .w_full()
        .h_4()
        .flex()
        .items_center()
        .when(enabled, |this| {
            this.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if let Some(video) = &mut this.video {
                        video.dragging = Some(slider);
                    }
                    this.update_slider(slider, event.position, cx);
                    cx.stop_propagation();
                }),
            )
        })
        .child(
            canvas(
                move |element_bounds, _, _| bounds.set(Some(element_bounds)),
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        )
        .child(
            div()
                .relative()
                .w_full()
                .h_1()
                .rounded_full()
                .bg(colors.element_background)
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .h_full()
                        .rounded_full()
                        .w(relative(fraction))
                        .bg(colors.text_accent),
                ),
        )
}

/// A layer covering the whole media area. Percentage sizes inside it resolve
/// against a definite box, which the area itself, a flex item, isn't.
fn media_layer() -> Div {
    div().absolute().top_0().left_0().size_full()
}

/// Shows `image` whole and as large as the media area allows. In flow, `img`
/// takes its height from the image's aspect ratio, so a portrait frame would
/// grow past the area and lose everything below it.
fn fit_to_area(image: Img) -> Img {
    image
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .object_fit(ObjectFit::Contain)
}

fn format_time(seconds: f64) -> String {
    let total = seconds.max(0.0).floor() as u64;
    let (hours, minutes, seconds) = (total / 3600, (total / 60) % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::point;

    #[test]
    fn test_media_kind() {
        assert_eq!(media_kind(Path::new("a/b.PNG")), Some(MediaKind::Image));
        assert_eq!(media_kind(Path::new("clip.mp4")), Some(MediaKind::Video));
        assert_eq!(media_kind(Path::new("main.rs")), None);
        assert_eq!(media_kind(Path::new("README")), None);
    }

    #[test]
    fn test_msys_drive_path() {
        assert_eq!(
            msys_drive_path("/c/Users/me/a.png"),
            Some(PathBuf::from("C:/Users/me/a.png"))
        );
        assert_eq!(msys_drive_path("/usr/lib/a.png"), None);
        assert_eq!(msys_drive_path("c/Users/a.png"), None);
    }

    #[test]
    fn test_format_time() {
        assert_eq!(format_time(0.0), "0:00");
        assert_eq!(format_time(65.4), "1:05");
        assert_eq!(format_time(3725.0), "1:02:05");
    }

    /// Lays `element` out the way the viewer's body does, below a header,
    /// and returns the body's and the element's bounds.
    fn layout_in_media_area(
        element: impl IntoElement + 'static,
        cx: &mut gpui::VisualTestContext,
    ) -> (Bounds<Pixels>, Bounds<Pixels>) {
        let body = Rc::new(Cell::new(None));
        let children = Rc::new(std::cell::RefCell::new(Vec::new()));
        cx.draw(point(px(0.), px(0.)), gpui::size(px(800.), px(600.)), {
            let body = body.clone();
            let children = children.clone();
            move |_, _| {
                div()
                    .flex()
                    .flex_col()
                    .w(px(800.))
                    .h(px(600.))
                    .child(div().flex_none().h(px(40.)))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_hidden()
                            .child(
                                canvas(move |bounds, _, _| body.set(Some(bounds)), |_, _, _, _| {})
                                    .absolute()
                                    .size_full(),
                            )
                            .child(media_layer().child(element).on_children_prepainted(
                                move |bounds, _, _| {
                                    *children.borrow_mut() = bounds;
                                },
                            )),
                    )
            }
        });
        let element_bounds = children.borrow().first().copied().unwrap();
        (body.get().unwrap(), element_bounds)
    }

    #[gpui::test]
    fn test_tall_media_fits_the_media_area(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        for (width, height) in [(1080, 1920), (1920, 1080), (1000, 1000)] {
            let frame = Arc::new(RenderImage::new(vec![image::Frame::new(
                image::RgbaImage::new(width, height),
            )]));
            let (body, image) = layout_in_media_area(fit_to_area(img(frame)), cx);
            assert!(
                image.top() >= body.top()
                    && image.left() >= body.left()
                    && image.bottom() <= body.bottom()
                    && image.right() <= body.right(),
                "a {width}x{height} frame laid out at {image:?}, outside the media area {body:?}"
            );
        }
    }

    #[gpui::test]
    fn test_video_card_shows_the_whole_thumbnail(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let cx = cx.add_empty_window();
        for (width, height) in [(1080, 1920), (1920, 1080), (1000, 1000)] {
            let frame = Arc::new(RenderImage::new(vec![image::Frame::new(
                image::RgbaImage::new(width, height),
            )]));
            let card = Rc::new(Cell::new(None));
            let thumbnail = Rc::new(Cell::new(None));
            cx.draw(point(px(0.), px(0.)), gpui::size(px(800.), px(600.)), {
                let card = card.clone();
                let thumbnail = thumbnail.clone();
                move |_, _| {
                    let container = div()
                        .on_children_prepainted(move |bounds, _, _| {
                            thumbnail.set(bounds.first().copied())
                        })
                        .id("card");
                    div()
                        .flex()
                        .w(px(800.))
                        .child(video_card(container, frame, "clip.mp4".into()))
                        .on_children_prepainted(move |bounds, _, _| {
                            card.set(bounds.first().copied())
                        })
                }
            });
            let card = card.get().unwrap();
            let thumbnail = thumbnail.get().unwrap();
            assert!(
                thumbnail.top() >= card.top()
                    && thumbnail.left() >= card.left()
                    && thumbnail.bottom() <= card.bottom()
                    && thumbnail.right() <= card.right(),
                "a {width}x{height} thumbnail laid out at {thumbnail:?}, outside its card {card:?}"
            );
            // The thumbnail keeps the video's shape, so none of it is cut off
            // or left as bars.
            let shape = thumbnail.size.width / thumbnail.size.height;
            assert!(
                (shape - width as f32 / height as f32).abs() < 0.02,
                "a {width}x{height} thumbnail laid out as {thumbnail:?}"
            );
            assert!(
                thumbnail.size.height > px(200.) && thumbnail.size.height <= px(224.),
                "a {width}x{height} thumbnail laid out as {thumbnail:?}"
            );
        }
    }

    #[test]
    fn test_local_media_path() {
        let directory =
            std::env::temp_dir().join(format!("media_viewer_test_{}", std::process::id()));
        let nested = directory.join("out dir");
        std::fs::create_dir_all(&nested).unwrap();
        let image = nested.join("shot.png");
        std::fs::write(&image, b"").unwrap();
        let text_file = directory.join("notes.txt");
        std::fs::write(&text_file, b"").unwrap();
        let roots = [directory.clone()];

        assert_eq!(
            local_media_path("out dir/shot.png", &roots),
            Some(image.clone())
        );
        assert_eq!(
            local_media_path("out%20dir/shot.png", &roots),
            Some(image.clone())
        );
        assert_eq!(
            local_media_path(&format!("`{}`", image.display()), &[]),
            Some(image.clone())
        );
        let url = url::Url::from_file_path(&image).unwrap();
        assert_eq!(local_media_path(url.as_str(), &[]), Some(image));
        assert_eq!(local_media_path("notes.txt", &roots), None);
        assert_eq!(local_media_path("missing.png", &roots), None);
        assert_eq!(local_media_path("https://example.com/a.png", &roots), None);
        // Byte 5, where a `file:` prefix would end, is inside the ellipsis.
        assert_eq!(local_media_path("yus…@example.com", &roots), None);

        std::fs::remove_dir_all(&directory).unwrap();
    }
}
