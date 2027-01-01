use std::sync::Arc;

use image::imageops::FilterType;
use tokio::runtime::Handle;

const TRAY_ICON_PX: u32 = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ToggleWindow,
    PlayPause,
    Next,
    Previous,
    Quit,
}

/// Converts packed RGBA8 pixels `[r, g, b, a]` to big-endian ARGB32 `[a, r, g, b]`
/// required by freedesktop `org.kde.StatusNotifierItem` `IconPixmap`.
#[cfg(any(target_os = "linux", test))]
pub fn rgba_to_argb_be(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        out.push(px[3]);
        out.push(px[0]);
        out.push(px[1]);
        out.push(px[2]);
    }
    out
}

fn decode_tray_rgba(pack: &str) -> (u32, u32, Vec<u8>) {
    let bytes = crate::ui::cat_assets::icon_png_bytes(pack);
    if let Ok(img) = image::load_from_memory(bytes) {
        let resized = img.resize_exact(TRAY_ICON_PX, TRAY_ICON_PX, FilterType::Lanczos3);
        let rgba = resized.to_rgba8();
        let (w, h) = rgba.dimensions();
        return (w, h, rgba.into_raw());
    }
    (
        TRAY_ICON_PX,
        TRAY_ICON_PX,
        vec![0; (TRAY_ICON_PX * TRAY_ICON_PX * 4) as usize],
    )
}

#[cfg(target_os = "linux")]
mod platform {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use tokio::runtime::Handle;
    use tokio::sync::mpsc::{self, UnboundedSender};
    use zbus::object_server::SignalEmitter;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    use super::{TrayAction, decode_tray_rgba, rgba_to_argb_be};

    type ActionFn = Arc<dyn Fn(TrayAction) + Send + Sync>;
    type SniPixmap = (i32, i32, Vec<u8>);
    type SniToolTip = (String, Vec<SniPixmap>, String, String);
    type DbusMenuProps = HashMap<String, OwnedValue>;
    type DbusMenuNode = (i32, DbusMenuProps, Vec<OwnedValue>);
    type DbusMenuLayout = (u32, DbusMenuNode);

    struct StatusNotifierItem {
        pixmap: Arc<Mutex<Vec<SniPixmap>>>,
        on_action: ActionFn,
    }

    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl StatusNotifierItem {
        #[zbus(property)]
        fn category(&self) -> String {
            "ApplicationStatus".to_string()
        }

        #[zbus(property)]
        fn id(&self) -> String {
            "lyra".to_string()
        }

        #[zbus(property)]
        fn title(&self) -> String {
            "Lyra".to_string()
        }

        #[zbus(property)]
        fn status(&self) -> String {
            "Active".to_string()
        }

        #[zbus(property)]
        fn icon_name(&self) -> String {
            String::new()
        }

        #[zbus(property)]
        fn icon_pixmap(&self) -> Vec<SniPixmap> {
            self.pixmap
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default()
        }

        #[zbus(signal)]
        async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

        #[zbus(property)]
        fn item_is_menu(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn menu(&self) -> OwnedObjectPath {
            OwnedObjectPath::try_from("/MenuBar").expect("valid object path")
        }

        #[zbus(property)]
        fn tool_tip(&self) -> SniToolTip {
            (
                String::new(),
                Vec::new(),
                "Lyra".to_string(),
                "YouTube Music Client".to_string(),
            )
        }

        fn activate(&self, _x: i32, _y: i32) {
            (self.on_action)(TrayAction::ToggleWindow);
        }

        fn secondary_activate(&self, _x: i32, _y: i32) {
            (self.on_action)(TrayAction::PlayPause);
        }

        fn context_menu(&self, _x: i32, _y: i32) {}

        fn scroll(&self, _delta: i32, _orientation: &str) {}
    }

    struct DbusMenu {
        on_action: ActionFn,
    }

    fn menu_item_props(id: i32) -> HashMap<String, OwnedValue> {
        let mut map = HashMap::new();
        match id {
            0 => {
                let _ = map.insert(
                    "children-display".to_string(),
                    OwnedValue::from(zbus::zvariant::Str::from_static("submenu")),
                );
            }
            1 => {
                let _ = map.insert(
                    "label".to_string(),
                    OwnedValue::from(zbus::zvariant::Str::from_static("Show / Hide Lyra")),
                );
                let _ = map.insert("enabled".to_string(), OwnedValue::from(true));
                let _ = map.insert("visible".to_string(), OwnedValue::from(true));
            }
            2 => {
                let _ = map.insert(
                    "label".to_string(),
                    OwnedValue::from(zbus::zvariant::Str::from_static("Play / Pause")),
                );
                let _ = map.insert("enabled".to_string(), OwnedValue::from(true));
                let _ = map.insert("visible".to_string(), OwnedValue::from(true));
            }
            3 => {
                let _ = map.insert(
                    "label".to_string(),
                    OwnedValue::from(zbus::zvariant::Str::from_static("Next Track")),
                );
                let _ = map.insert("enabled".to_string(), OwnedValue::from(true));
                let _ = map.insert("visible".to_string(), OwnedValue::from(true));
            }
            4 => {
                let _ = map.insert(
                    "label".to_string(),
                    OwnedValue::from(zbus::zvariant::Str::from_static("Previous Track")),
                );
                let _ = map.insert("enabled".to_string(), OwnedValue::from(true));
                let _ = map.insert("visible".to_string(), OwnedValue::from(true));
            }
            5 => {
                let _ = map.insert(
                    "type".to_string(),
                    OwnedValue::from(zbus::zvariant::Str::from_static("separator")),
                );
                let _ = map.insert("visible".to_string(), OwnedValue::from(true));
            }
            6 => {
                let _ = map.insert(
                    "label".to_string(),
                    OwnedValue::from(zbus::zvariant::Str::from_static("Quit Lyra")),
                );
                let _ = map.insert("enabled".to_string(), OwnedValue::from(true));
                let _ = map.insert("visible".to_string(), OwnedValue::from(true));
            }
            _ => {}
        }
        map
    }

    fn build_child_node(id: i32) -> OwnedValue {
        let props = menu_item_props(id);
        let empty: Vec<OwnedValue> = Vec::new();
        OwnedValue::try_from(Value::from((id, props, empty)))
            .expect("valid dbusmenu child node")
    }

    #[zbus::interface(name = "com.canonical.dbusmenu")]
    impl DbusMenu {
        #[zbus(property)]
        fn version(&self) -> u32 {
            3
        }

        #[zbus(property)]
        fn status(&self) -> String {
            "normal".to_string()
        }

        fn get_layout(
            &self,
            parent_id: i32,
            _recursion_depth: i32,
            _property_names: Vec<String>,
        ) -> DbusMenuLayout {
            if parent_id == 0 {
                let children = vec![
                    build_child_node(1),
                    build_child_node(2),
                    build_child_node(3),
                    build_child_node(4),
                    build_child_node(5),
                    build_child_node(6),
                ];
                (1, (0, menu_item_props(0), children))
            } else {
                (1, (parent_id, menu_item_props(parent_id), Vec::new()))
            }
        }

        fn get_group_properties(
            &self,
            ids: Vec<i32>,
            _property_names: Vec<String>,
        ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
            ids.into_iter()
                .map(|id| (id, menu_item_props(id)))
                .collect()
        }

        fn get_property(&self, id: i32, name: &str) -> OwnedValue {
            menu_item_props(id)
                .remove(name)
                .unwrap_or_else(|| OwnedValue::from(zbus::zvariant::Str::from_static("")))
        }

        fn about_to_show(&self, _id: i32) -> bool {
            false
        }

        fn event(&self, id: i32, event_id: &str, _data: Value<'_>, _timestamp: u32) {
            if event_id != "clicked" {
                return;
            }
            let action = match id {
                1 => Some(TrayAction::ToggleWindow),
                2 => Some(TrayAction::PlayPause),
                3 => Some(TrayAction::Next),
                4 => Some(TrayAction::Previous),
                6 => Some(TrayAction::Quit),
                _ => None,
            };
            if let Some(act) = action {
                (self.on_action)(act);
            }
        }
    }

    pub struct PlatformTray {
        available: Arc<AtomicBool>,
        icon_tx: UnboundedSender<String>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for PlatformTray {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl PlatformTray {
        pub fn spawn(rt: &Handle, icon_pack: &str, on_action: ActionFn) -> Self {
            let available = Arc::new(AtomicBool::new(false));
            let avail_bg = Arc::clone(&available);
            let (w, h, rgba) = decode_tray_rgba(icon_pack);
            let pixmap = Arc::new(Mutex::new(vec![(w as i32, h as i32, rgba_to_argb_be(&rgba))]));
            let pixmap_bg = Arc::clone(&pixmap);
            let (icon_tx, mut icon_rx) = mpsc::unbounded_channel::<String>();

            let task = rt.spawn(async move {
                let service_name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
                let sni = StatusNotifierItem {
                    pixmap: pixmap_bg,
                    on_action: Arc::clone(&on_action),
                };
                let menu = DbusMenu { on_action };

                let conn = match zbus::connection::Builder::session()
                    .and_then(|b| b.name(service_name.as_str()))
                    .and_then(|b| b.serve_at("/StatusNotifierItem", sni))
                    .and_then(|b| b.serve_at("/MenuBar", menu))
                {
                    Ok(builder) => match builder.build().await {
                        Ok(c) => c,
                        Err(err) => {
                            eprintln!("[lyra-tray] session D-Bus unavailable: {err}");
                            return;
                        }
                    },
                    Err(err) => {
                        eprintln!("[lyra-tray] failed to register tray D-Bus service: {err}");
                        return;
                    }
                };

                match conn
                    .call_method(
                        Some("org.kde.StatusNotifierWatcher"),
                        "/StatusNotifierWatcher",
                        Some("org.kde.StatusNotifierWatcher"),
                        "RegisterStatusNotifierItem",
                        &service_name,
                    )
                    .await
                {
                    Ok(_) => {
                        avail_bg.store(true, Ordering::Release);
                    }
                    Err(err) => {
                        eprintln!(
                            "[lyra-tray] StatusNotifierWatcher not active (no system tray host): {err}"
                        );
                        return;
                    }
                }

                // Keep D-Bus connection alive and apply live tray icon pack updates.
                while let Some(pack) = icon_rx.recv().await {
                    let (nw, nh, nrgba) = decode_tray_rgba(&pack);
                    if let Ok(mut guard) = pixmap.lock() {
                        *guard = vec![(nw as i32, nh as i32, rgba_to_argb_be(&nrgba))];
                    }
                    if let Ok(iface_ref) = conn
                        .object_server()
                        .interface::<_, StatusNotifierItem>("/StatusNotifierItem")
                        .await
                    {
                        let _ = StatusNotifierItem::new_icon(iface_ref.signal_emitter()).await;
                    }
                }
                drop(conn);
            });

            Self {
                available,
                icon_tx,
                task,
            }
        }

        pub fn set_icon_pack(&self, pack: &str) {
            let _ = self.icon_tx.send(pack.to_string());
        }

        pub fn is_available(&self) -> bool {
            self.available.load(Ordering::Acquire)
        }
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod platform {
    use std::sync::Arc;
    use std::thread;

    use tokio::runtime::Handle;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    use super::{TrayAction, decode_tray_rgba};

    type ActionFn = Arc<dyn Fn(TrayAction) + Send + Sync>;

    pub struct PlatformTray {
        tray: Option<TrayIcon>,
    }

    impl PlatformTray {
        pub fn spawn(_rt: &Handle, icon_pack: &str, on_action: ActionFn) -> Self {
            let (w, h, rgba) = decode_tray_rgba(icon_pack);
            let Ok(icon) = Icon::from_rgba(rgba, w, h) else {
                return Self { tray: None };
            };

            let item_toggle = MenuItem::new("Show / Hide Lyra", true, None);
            let item_play = MenuItem::new("Play / Pause", true, None);
            let item_next = MenuItem::new("Next Track", true, None);
            let item_prev = MenuItem::new("Previous Track", true, None);
            let item_quit = MenuItem::new("Quit Lyra", true, None);

            let id_toggle = item_toggle.id().clone();
            let id_play = item_play.id().clone();
            let id_next = item_next.id().clone();
            let id_prev = item_prev.id().clone();
            let id_quit = item_quit.id().clone();

            let menu = Menu::new();
            let _ = menu.append_items(&[
                &item_toggle,
                &item_play,
                &item_next,
                &item_prev,
                &PredefinedMenuItem::separator(),
                &item_quit,
            ]);

            let tray = TrayIconBuilder::new()
                .with_tooltip("Lyra")
                .with_icon(icon)
                .with_menu(Box::new(menu))
                .build()
                .ok();

            if tray.is_some() {
                let act_menu = Arc::clone(&on_action);
                let _ = thread::Builder::new()
                    .name("lyra-tray-menu".to_string())
                    .stack_size(256 * 1024)
                    .spawn(move || {
                        let rx = MenuEvent::receiver();
                        while let Ok(ev) = rx.recv() {
                            if ev.id == id_toggle {
                                act_menu(TrayAction::ToggleWindow);
                            } else if ev.id == id_play {
                                act_menu(TrayAction::PlayPause);
                            } else if ev.id == id_next {
                                act_menu(TrayAction::Next);
                            } else if ev.id == id_prev {
                                act_menu(TrayAction::Previous);
                            } else if ev.id == id_quit {
                                act_menu(TrayAction::Quit);
                            }
                        }
                    });

                let _ = thread::Builder::new()
                    .name("lyra-tray-icon".to_string())
                    .stack_size(256 * 1024)
                    .spawn(move || {
                        let rx = TrayIconEvent::receiver();
                        while let Ok(ev) = rx.recv() {
                            if let TrayIconEvent::Click {
                                button: MouseButton::Left,
                                button_state: MouseButtonState::Up,
                                ..
                            } = ev
                            {
                                on_action(TrayAction::ToggleWindow);
                            }
                        }
                    });
            }

            Self { tray }
        }

        pub fn set_icon_pack(&self, pack: &str) {
            if let Some(tray) = self.tray.as_ref() {
                let (w, h, rgba) = decode_tray_rgba(pack);
                if let Ok(icon) = Icon::from_rgba(rgba, w, h) {
                    let _ = tray.set_icon(Some(icon));
                }
            }
        }

        pub fn is_available(&self) -> bool {
            self.tray.is_some()
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
mod platform {
    use std::sync::Arc;
    use tokio::runtime::Handle;
    use super::TrayAction;

    pub struct PlatformTray;
    impl PlatformTray {
        pub fn spawn(
            _rt: &Handle,
            _icon_pack: &str,
            _on_action: Arc<dyn Fn(TrayAction) + Send + Sync>,
        ) -> Self {
            Self
        }
        pub fn set_icon_pack(&self, _pack: &str) {}
        pub fn is_available(&self) -> bool {
            false
        }
    }
}

/// Cross-platform system tray integration:
/// - Linux: native `org.kde.StatusNotifierItem` + `com.canonical.dbusmenu` over `zbus` (0 GTK3 RAM bloat)
/// - Windows & macOS: native `tray-icon`
pub struct TrayBridge {
    inner: platform::PlatformTray,
}

impl TrayBridge {
    pub fn spawn<F>(rt: &Handle, icon_pack: &str, on_action: F) -> Self
    where
        F: Fn(TrayAction) + Send + Sync + 'static,
    {
        Self {
            inner: platform::PlatformTray::spawn(rt, icon_pack, Arc::new(on_action)),
        }
    }

    pub fn set_icon_pack(&self, pack: &str) {
        self.inner.set_icon_pack(pack);
    }

    pub fn is_available(&self) -> bool {
        self.inner.is_available()
    }
}

#[cfg(test)]
mod tests {
    use super::rgba_to_argb_be;

    #[test]
    fn converts_rgba_pixels_to_network_order_argb32() {
        let rgba = [0x11, 0x22, 0x33, 0xFF, 0xAA, 0xBB, 0xCC, 0x80];
        let argb = rgba_to_argb_be(&rgba);
        assert_eq!(argb, vec![0xFF, 0x11, 0x22, 0x33, 0x80, 0xAA, 0xBB, 0xCC]);
    }
}
