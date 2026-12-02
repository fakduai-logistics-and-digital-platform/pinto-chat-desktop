//! Image viewer in its own window: the picture large in the middle, a strip of
//! every image in the chat along the bottom, arrows to step through them, and
//! a save button. One viewer window is reused; opening another image moves it.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{ContextMenuExt, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::{
    format,
    store::Store,
    theme::PaletteExt,
    ui::widgets::{icon, tnum},
};

const STRIP_THUMB: f32 = 56.;
/// Heights of the title bar and the thumbnail strip, and the stage's padding.
const BAR_H: f32 = 48.;
const STRIP_H: f32 = 76.;
const STAGE_PAD: f32 = 24.;

#[derive(Clone)]
struct Item {
    message_id: String,
    url: String,
    sender: String,
    created_at: String,
}

pub struct ImageViewer {
    store: Entity<Store>,
    chat_id: String,
    items: Vec<Item>,
    index: usize,
    strip: ScrollHandle,
    focus: FocusHandle,
    /// Result of the last copy or save, shown on its button for a moment.
    done: Option<Done>,
    done_epoch: u64,
}

#[derive(Clone, Copy, PartialEq)]
enum Done {
    Copied,
    Saved,
    SaveFailed,
}

struct ViewerWindow {
    handle: AnyWindowHandle,
    view: WeakEntity<ImageViewer>,
}
impl Global for ViewerWindow {}

/// Opens (or moves the open viewer to) `message_id` in `chat_id`.
pub fn open(store: Entity<Store>, chat_id: &str, message_id: &str, cx: &mut App) {
    if let Some(existing) = cx.try_global::<ViewerWindow>()
        && let Some(view) = existing.view.upgrade()
    {
        let handle = existing.handle;
        view.update(cx, |v, cx| v.show(chat_id, message_id, cx));
        if handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
        {
            return;
        }
    }

    let bounds = Bounds::centered(None, size(px(1040.), px(760.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("รูปภาพ".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(12.), px(14.))),
        }),
        window_min_size: Some(size(px(480.), px(400.))),
        ..Default::default()
    };
    let (chat, message) = (chat_id.to_string(), message_id.to_string());
    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| {
            let mut v = ImageViewer {
                store: store.clone(),
                chat_id: String::new(),
                items: Vec::new(),
                index: 0,
                strip: ScrollHandle::new(),
                focus: cx.focus_handle(),
                done: None,
                done_epoch: 0,
            };
            v.show(&chat, &message, cx);
            window.focus(&v.focus, cx);
            // Redraw as image bytes arrive in the shared cache.
            cx.observe(&store, |_, _, cx| cx.notify()).detach();
            v
        })
    });
    match opened {
        Ok((handle, view)) => cx.set_global(ViewerWindow {
            handle,
            view: view.downgrade(),
        }),
        Err(e) => log::warn!("open image viewer: {e:#}"),
    }
}

impl ImageViewer {
    fn show(&mut self, chat_id: &str, message_id: &str, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        self.chat_id = chat_id.to_string();
        self.items = store
            .all_messages(chat_id)
            .into_iter()
            .filter(|m| !m.unsent())
            .filter_map(|m| {
                Some(Item {
                    url: m.image_url()?,
                    sender: store.sender_name(&m),
                    created_at: m.created_at.clone(),
                    message_id: m.message_id,
                })
            })
            .collect();
        self.index = self
            .items
            .iter()
            .position(|i| i.message_id == message_id)
            .unwrap_or(self.items.len().saturating_sub(1));
        self.strip.scroll_to_item(self.index);
        cx.notify();
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let next = self.index as isize + delta;
        if next >= 0 && (next as usize) < self.items.len() {
            self.index = next as usize;
            self.strip.scroll_to_item(self.index);
            cx.notify();
        }
    }

    fn current_image(&self, cx: &mut Context<Self>) -> Option<Arc<Image>> {
        let url = self.items.get(self.index)?.url.clone();
        self.store.update(cx, |s, cx| s.image(&url, cx))
    }

    /// Saves the current picture with its own format's extension.
    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(image) = self.current_image(cx) else {
            return;
        };
        let ext = match image.format() {
            ImageFormat::Jpeg => "jpg",
            ImageFormat::Gif => "gif",
            ImageFormat::Webp => "webp",
            ImageFormat::Svg => "svg",
            _ => "png",
        };
        let dir = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        let name = format!(
            "Pinto {}.{ext}",
            chrono::Local::now().format("%Y-%m-%d %H.%M.%S")
        );
        let rx = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else {
                return; // cancelled
            };
            let result = std::fs::write(&path, image.bytes());
            if let Err(e) = &result {
                log::warn!("save image: {e}");
            }
            this.update(cx, |this, cx| {
                this.flash(
                    if result.is_ok() {
                        Done::Saved
                    } else {
                        Done::SaveFailed
                    },
                    cx,
                )
            })
            .ok();
        })
        .detach();
    }

    /// Shows `done` on its button, then puts the button back after 2 s.
    fn flash(&mut self, done: Done, cx: &mut Context<Self>) {
        self.done = Some(done);
        self.done_epoch += 1;
        let epoch = self.done_epoch;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(2000))
                .await;
            this.update(cx, |this, cx| {
                if this.done_epoch == epoch {
                    this.done = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(image) = self.current_image(cx) {
            cx.write_to_clipboard(ClipboardItem::new_image(&image));
            self.flash(Done::Copied, cx);
        }
    }
}

impl Focusable for ImageViewer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ImageViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Same palette as the main window, light or dark with the app.
        let p = cx.palette();
        let (ink, muted) = (p.ink_secondary, p.ink_subtitle);
        let (hover, bar, hairline, shadow) = (p.surface_muted, p.surface, p.hairline, p.shadow);
        let current = self.items.get(self.index).cloned();
        let image = self.current_image(cx);
        let count = self.items.len();
        // The picture gets an exact size, fitted to the free area with its own
        // proportions and never past its pixel size. Left to `size_full`, GPUI
        // lays it out at the file's height and it overflows, looking stretched.
        let fitted = current
            .as_ref()
            .and_then(|i| self.store.read(cx).image_size(&i.url))
            .map(|(w, h)| {
                let vp = window.viewport_size();
                let strip = if count > 1 { STRIP_H } else { 0. };
                let area_w = f32::from(vp.width) - 2. * STAGE_PAD;
                let area_h = f32::from(vp.height) - BAR_H - strip - 2. * STAGE_PAD;
                let (w, h) = (w as f32, h as f32);
                let scale = (area_w / w).min(area_h / h).clamp(0.01, 1.);
                (w * scale, h * scale)
            });
        let (has_prev, has_next) = (self.index > 0, self.index + 1 < count);

        let done = self.done;
        let (ok, bad) = (p.primary_ink, p.error_strong);
        let bar_button = |id: &'static str, name: IconName, label: &'static str| {
            // After the action: a check and the past-tense label, in the accent.
            let (name, label, ink) = match (id, done) {
                ("viewer-copy", Some(Done::Copied)) => (IconName::Check, "คัดลอกแล้ว", ok),
                ("viewer-save", Some(Done::Saved)) => (IconName::Check, "บันทึกแล้ว", ok),
                ("viewer-save", Some(Done::SaveFailed)) => {
                    (IconName::CircleAlert, "บันทึกไม่สำเร็จ", bad)
                }
                _ => (name, label, ink),
            };
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(32.))
                .px(px(10.))
                .rounded(px(8.))
                .cursor_pointer()
                .text_size(px(13.))
                .text_color(ink)
                .hover(move |s| s.bg(hover))
                .child(icon(name, 16., ink))
                .child(label)
        };
        let arrow = |id: &'static str, name: IconName, enabled: bool| {
            div()
                .id(id)
                .size(px(44.))
                .flex_none()
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(bar)
                .border_1()
                .border_color(hairline)
                .shadow(vec![BoxShadow {
                    color: shadow,
                    offset: point(px(0.), px(2.)),
                    blur_radius: px(8.),
                    spread_radius: px(0.),
                    inset: false,
                }])
                .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(hover)))
                .when(!enabled, |d| d.opacity(0.))
                .child(icon(name, 22., ink))
        };

        let thumbs: Vec<AnyElement> = self
            .items
            .clone()
            .into_iter()
            .enumerate()
            .map(|(i, item)| {
                let thumb = self.store.update(cx, |s, cx| s.image(&item.url, cx));
                let selected = i == self.index;
                div()
                    .id(SharedString::from(format!("thumb-{}", item.message_id)))
                    .size(px(STRIP_THUMB))
                    .flex_none()
                    .rounded(px(6.))
                    .overflow_hidden()
                    .border_2()
                    .border_color(if selected {
                        p.primary
                    } else {
                        Hsla::transparent_black()
                    })
                    .when(!selected, |d| d.opacity(0.6).hover(|s| s.opacity(1.)))
                    .cursor_pointer()
                    .bg(p.surface_muted)
                    .children(thumb.map(|t| {
                        img(t)
                            .size(px(STRIP_THUMB - 4.))
                            .rounded(px(4.))
                            .object_fit(ObjectFit::Cover)
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.index = i;
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();

        div()
            .id("image-viewer")
            .track_focus(&self.focus)
            .key_context("ImageViewer")
            .size_full()
            .bg(p.background)
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "left" => this.step(-1, cx),
                    "right" => this.step(1, cx),
                    "escape" => window.remove_window(),
                    _ => {}
                }
            }))
            // Title bar: who sent it and when, position, actions.
            .child(
                div()
                    .h(px(BAR_H))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .pl(px(88.))
                    .pr(px(12.))
                    .bg(bar)
                    .border_b_1()
                    .border_color(p.divider)
                    .child(div().flex_1().min_w_0().flex().flex_col().when_some(
                        current.clone(),
                        |d, item| {
                            d.child(
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ink)
                                    .child(item.sender),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(muted)
                                    .font_features(tnum())
                                    .child(format!(
                                        "{} {} · {}/{}",
                                        format::date_divider(&item.created_at),
                                        format::time(&item.created_at),
                                        self.index + 1,
                                        count
                                    )),
                            )
                        },
                    ))
                    .child(
                        bar_button("viewer-copy", IconName::Copy, "คัดลอก")
                            .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                    )
                    .child(
                        bar_button("viewer-save", IconName::Download, "บันทึก")
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    ),
            )
            // The picture, with arrows either side.
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(STAGE_PAD))
                    .child(match image {
                        Some(i) => {
                            // Right click: the same actions as the bar, plus stepping.
                            let view = cx.entity().downgrade();
                            div()
                                .id("viewer-image")
                                .flex_none()
                                .child(match fitted {
                                    Some((w, h)) => img(i).w(px(w)).h(px(h)),
                                    // Size unknown (rare formats): let it fill, contained.
                                    None => img(i).size_full().object_fit(ObjectFit::Contain),
                                })
                                .context_menu(move |menu, _, _| {
                                    let act =
                                        |f: fn(&mut ImageViewer, &mut Context<ImageViewer>)| {
                                            let view = view.clone();
                                            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                                view.update(cx, f).ok();
                                            }
                                        };
                                    menu.item(
                                        PopupMenuItem::new("คัดลอกรูปภาพ")
                                            .icon(IconName::Copy)
                                            .on_click(act(|v, cx| v.copy(cx))),
                                    )
                                    .item(
                                        PopupMenuItem::new("บันทึกรูปภาพ…")
                                            .icon(IconName::Download)
                                            .on_click(act(|v, cx| v.save(cx))),
                                    )
                                    .separator()
                                    .item(
                                        PopupMenuItem::new("รูปก่อนหน้า")
                                            .icon(IconName::ChevronLeft)
                                            .disabled(!has_prev)
                                            .on_click(act(|v, cx| v.step(-1, cx))),
                                    )
                                    .item(
                                        PopupMenuItem::new("รูปถัดไป")
                                            .icon(IconName::ChevronRight)
                                            .disabled(!has_next)
                                            .on_click(act(|v, cx| v.step(1, cx))),
                                    )
                                })
                                .into_any_element()
                        }
                        None => div()
                            .text_size(px(13.))
                            .text_color(muted)
                            .child(if count == 0 {
                                "ไม่มีรูปภาพในแชทนี้"
                            } else {
                                "กำลังโหลดรูป…"
                            })
                            .into_any_element(),
                    })
                    .child(
                        div()
                            .absolute()
                            .left(px(16.))
                            .top_0()
                            .bottom_0()
                            .flex()
                            .items_center()
                            .child(
                                arrow("viewer-prev", IconName::ChevronLeft, has_prev)
                                    .on_click(cx.listener(|this, _, _, cx| this.step(-1, cx))),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .right(px(16.))
                            .top_0()
                            .bottom_0()
                            .flex()
                            .items_center()
                            .child(
                                arrow("viewer-next", IconName::ChevronRight, has_next)
                                    .on_click(cx.listener(|this, _, _, cx| this.step(1, cx))),
                            ),
                    ),
            )
            // Every image in the chat, oldest to newest.
            .when(count > 1, |d| {
                d.child(
                    div()
                        .id("viewer-strip")
                        .h(px(STRIP_H))
                        .flex_none()
                        .bg(bar)
                        .border_t_1()
                        .border_color(p.divider)
                        .overflow_x_scroll()
                        .track_scroll(&self.strip)
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(12.))
                        .children(thumbs),
                )
            })
    }
}
