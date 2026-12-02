//! System tray: the macOS menu bar and the Windows notification area.
//!
//! The icon is the Pinto logo (vector, `assets/icons/tray.svg`) with the unread count (as a title on macOS, in the tooltip on
//! Windows). Its menu opens the window, jumps to chats with unread messages,
//! toggles notifications and quits. Tray events arrive on `tray-icon`'s
//! handlers and are forwarded over a channel to a GPUI task, so all state
//! changes happen on the UI thread.

use gpui_kit::*;

/// Brings the main window back from the tray (or from hidden / minimized).
pub fn show_window(cx: &mut App) {
    cx.activate(true);
    for handle in cx.windows() {
        handle
            .update(cx, |_, window, _| window.activate_window())
            .ok();
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub use imp::install;

/// No tray on other platforms (Linux would need GTK).
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn install(_store: Entity<crate::store::Store>, _cx: &mut App) {}

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod imp {
    use std::collections::HashMap;

    use futures::StreamExt;
    use futures::channel::mpsc::unbounded;
    use gpui_kit::*;
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
        menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem},
    };

    use super::show_window;
    use crate::{env::APP_NAME, format, store::Store};

    /// Chats listed under the unread count.
    const MENU_CHATS: usize = 5;

    #[derive(Clone)]
    enum Action {
        Open,
        OpenChat(String),
        ToggleNotifications,
        Quit,
    }

    enum Event {
        Menu(MenuId),
        /// Left click on the icon, Windows only (its menu is on right click).
        IconClick,
    }

    struct Tray {
        icon: TrayIcon,
        actions: HashMap<MenuId, Action>,
        /// What the menu was last built from, to skip identical rebuilds.
        shown: String,
    }

    /// Keeps the tray alive for the app's lifetime.
    struct TrayGlobal(#[allow(dead_code)] Entity<TrayHolder>);
    impl Global for TrayGlobal {}

    struct TrayHolder {
        tray: Tray,
        _observe: Subscription,
    }

    pub fn install(store: Entity<Store>, cx: &mut App) {
        let icon = match logo_icon()
            .and_then(|rgba| Icon::from_rgba(rgba, ICON_PX, ICON_PX).map_err(|e| e.to_string()))
        {
            Ok(i) => i,
            Err(e) => {
                log::warn!("tray icon: {e}");
                return;
            }
        };
        let built = TrayIconBuilder::new()
            .with_icon(icon)
            // Windows: left click opens the window, right click shows the menu.
            // macOS: the menu opens on click, as menu bar items do.
            .with_menu_on_left_click(cfg!(target_os = "macos"))
            // macOS tints a template image to suit light and dark menu bars.
            .with_icon_as_template(cfg!(target_os = "macos"))
            .with_tooltip(APP_NAME)
            .with_menu(Box::new(Menu::new()))
            .build();
        let icon = match built {
            Ok(i) => i,
            Err(e) => {
                log::warn!("create tray icon: {e}");
                return;
            }
        };

        let (tx, mut rx) = unbounded();
        let menu_tx = tx.clone();
        MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
            let _ = menu_tx.unbounded_send(Event::Menu(e.id));
        }));
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
            if cfg!(target_os = "windows")
                && let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = e
            {
                let _ = tx.unbounded_send(Event::IconClick);
            }
        }));

        let holder = cx.new(|cx| {
            let observe = cx.observe(&store, |this: &mut TrayHolder, store, cx| {
                this.tray.refresh(&store, cx);
            });
            let mut tray = Tray {
                icon,
                actions: HashMap::new(),
                shown: String::new(),
            };
            tray.refresh(&store, cx);
            TrayHolder {
                tray,
                _observe: observe,
            }
        });

        let weak = holder.downgrade();
        cx.spawn(async move |cx| {
            while let Some(event) = rx.next().await {
                let action = weak
                    .read_with(cx, |h, _| match &event {
                        Event::Menu(id) => h.tray.actions.get(id).cloned(),
                        Event::IconClick => Some(Action::Open),
                    })
                    .ok()
                    .flatten();
                let Some(action) = action else { continue };
                let store = store.clone();
                cx.update(|cx| run(action, store, cx));
            }
        })
        .detach();

        cx.set_global(TrayGlobal(holder));
    }

    fn run(action: Action, store: Entity<Store>, cx: &mut App) {
        match action {
            Action::Open => show_window(cx),
            Action::OpenChat(id) => {
                show_window(cx);
                store.update(cx, |s, cx| s.select_chat(Some(id), cx));
            }
            Action::ToggleNotifications => store.update(cx, |s, cx| {
                s.update_settings(
                    |st| st.notifications_enabled = !st.notifications_enabled,
                    cx,
                )
            }),
            Action::Quit => cx.quit(),
        }
    }

    impl Tray {
        fn refresh(&mut self, store: &Entity<Store>, cx: &App) {
            let s = store.read(cx);
            let signed_in = s.user.is_some();
            let total = s.total_unread();
            let chats: Vec<(String, String, i64)> = s
                .unread_chats()
                .into_iter()
                .take(MENU_CHATS)
                .map(|c| {
                    (
                        c.chat_id.clone(),
                        c.display_name().to_string(),
                        c.unread_count,
                    )
                })
                .collect();
            let notify = s.settings.notifications_enabled;
            let shown = format!("{signed_in}|{total}|{notify}|{chats:?}");
            if shown == self.shown {
                return;
            }
            self.shown = shown;

            let count = if total > 99 {
                "99+".to_string()
            } else {
                total.to_string()
            };
            let _ = self.icon.set_tooltip(Some(if total > 0 {
                format!("{APP_NAME} · ยังไม่ได้อ่าน {count}")
            } else {
                APP_NAME.to_string()
            }));
            #[cfg(target_os = "macos")]
            self.icon
                .set_title((total > 0).then(|| format!(" {count}")));

            let menu = Menu::new();
            let mut actions = HashMap::new();
            let mut add = |item: MenuItem, action: Action| {
                actions.insert(item.id().clone(), action);
                let _ = menu.append(&item);
            };
            add(
                MenuItem::new(format!("เปิด {APP_NAME}"), true, None),
                Action::Open,
            );
            let _ = menu.append(&PredefinedMenuItem::separator());
            if !signed_in {
                let _ = menu.append(&MenuItem::new("ยังไม่ได้เข้าสู่ระบบ", false, None));
            } else if chats.is_empty() {
                let _ = menu.append(&MenuItem::new("ไม่มีข้อความใหม่", false, None));
            } else {
                let _ = menu.append(&MenuItem::new(format!("ข้อความใหม่ {count}"), false, None));
                for (id, name, n) in chats {
                    add(
                        MenuItem::new(format!("{} ({n})", format::truncate(&name, 32)), true, None),
                        Action::OpenChat(id),
                    );
                }
            }
            let _ = menu.append(&PredefinedMenuItem::separator());
            let toggle = CheckMenuItem::new("แจ้งเตือนข้อความใหม่", true, notify, None);
            actions.insert(toggle.id().clone(), Action::ToggleNotifications);
            let _ = menu.append(&toggle);
            let _ = menu.append(&PredefinedMenuItem::separator());
            let quit = MenuItem::new(format!("ออกจาก {APP_NAME}"), true, None);
            actions.insert(quit.id().clone(), Action::Quit);
            let _ = menu.append(&quit);

            self.icon.set_menu(Some(Box::new(menu)));
            self.actions = actions;
        }
    }

    /// The Pinto logo as a vector, traced from the app icon without its green
    /// background: an `ink` layer (the whole silhouette) and a cream `fill` layer.
    const TRAY_SVG: &str = include_str!("../assets/icons/tray.svg");

    /// macOS: 18 pt at 2x. Windows: 32 px, scaled for the notification area.
    const ICON_PX: u32 = if cfg!(target_os = "macos") { 36 } else { 32 };

    /// macOS gets a template image (the menu bar recolours it), drawn from the
    /// letter layer only: the full silhouette merges into blobs at 18 pt.
    /// Windows keeps the logo's own colours.
    fn logo_svg() -> String {
        if cfg!(target_os = "macos") {
            TRAY_SVG
                .lines()
                .filter(|l| !l.contains(r#"id="ink""#))
                .collect::<Vec<_>>()
                .join("\n")
                .replace(r##"fill="#FFFFF1""##, r##"fill="#000000""##)
        } else {
            TRAY_SVG.to_string()
        }
    }

    /// Renders the logo to straight (not premultiplied) RGBA, square.
    fn logo_icon() -> Result<Vec<u8>, String> {
        use resvg::{tiny_skia, usvg};
        let tree = usvg::Tree::from_str(&logo_svg(), &usvg::Options::default())
            .map_err(|e| e.to_string())?;
        let mut pixmap = tiny_skia::Pixmap::new(ICON_PX, ICON_PX).ok_or("pixmap")?;
        let size = tree.size();
        let scale = ICON_PX as f32 / size.width().max(size.height());
        resvg::render(
            &tree,
            tiny_skia::Transform::from_scale(scale, scale),
            &mut pixmap.as_mut(),
        );
        Ok(pixmap
            .pixels()
            .iter()
            .flat_map(|p| {
                let c = p.demultiply();
                [c.red(), c.green(), c.blue(), c.alpha()]
            })
            .collect())
    }

    #[cfg(test)]
    mod tests {
        #[::core::prelude::v1::test]
        fn tray_logo_renders_with_clear_background() {
            let px = super::logo_icon().unwrap();
            let n = super::ICON_PX as usize;
            assert_eq!(px.len(), n * n * 4);
            // Corners are transparent (no background), the logo is drawn.
            assert_eq!(px[3], 0);
            assert!(px.chunks(4).filter(|p| p[3] == 255).count() > n * n / 10);
        }
    }
}
