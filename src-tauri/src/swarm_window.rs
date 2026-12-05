//! dcv2-013: a tab's Swarm page in a window of its own, beside the terminal.
//!
//! One Swarm window per tab, labelled `swarm-<tab id>` and loaded as
//! `index.html?swarm=<tab id>`. It is not an account window: it is never saved
//! in `state.json`, never restored at launch, never archived, and it does not
//! count as a window left open when an account window closes. It goes when its
//! tab closes or its tab's window closes. Its data comes from the same readers
//! as the in-page view (`swarm_tab`, `hub_tab`, `read_run`); opening it is the
//! only thing this module adds, since a page may not create or focus a window
//! (`capabilities/default.json` grants neither).

use crate::store::StateStore;
use serde::Deserialize;
use std::sync::{Condvar, Mutex};
use tauri::{AppHandle, Manager};

/// The label prefix of a Swarm window.
pub const SWARM_LABEL_PREFIX: &str = "swarm-";

/// The size a Swarm window opens at when none was remembered (logical px).
pub const DEFAULT_SIZE: (f64, f64) = (960.0, 720.0);
/// The smallest remembered size kept (logical px).
pub const MIN_SIZE: (f64, f64) = (480.0, 360.0);
/// The largest remembered size kept (logical px).
pub const MAX_SIDE: f64 = 8192.0;
/// A remembered position is kept only when this point of the window
/// (from its top-left corner) is on a screen, so the title bar can be reached.
const GRAB_POINT: (f64, f64) = (48.0, 16.0);

/// A screen's place on the desktop, in the desktop's own units ([`Desktop`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The place the page remembered for the last Swarm window: its outer
/// position in physical px with the window's scale at the time, and its inner
/// size in logical px. No `scale`: kept by a build before dcv2-015, whose
/// position (physical px over the scale) can name a spot on two monitors of
/// different scales; only its size is used.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub scale: Option<f64>,
}

/// A monitor as tao reports it: position and size in physical px, and its scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Monitor {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub scale: f64,
}

/// The coordinates the system places windows in (dcv2-015).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Desktop {
    /// macOS: points. tao reports a monitor's or a window's position as its
    /// points times that monitor's or window's own scale.
    Points,
    /// Windows and Linux: physical px, one space for every monitor.
    Physical,
}

impl Desktop {
    /// This build's desktop.
    pub const HOST: Desktop = if cfg!(target_os = "macos") {
        Desktop::Points
    } else {
        Desktop::Physical
    };

    /// A monitor's place in this desktop.
    pub fn rect(self, m: &Monitor) -> Rect {
        let scale = match self {
            Desktop::Points => m.scale.max(0.1),
            Desktop::Physical => 1.0,
        };
        Rect {
            x: m.x / scale,
            y: m.y / scale,
            width: m.width / scale,
            height: m.height / scale,
        }
    }

    /// How many desktop units one logical px of a window at `scale` is.
    fn per_logical_px(self, scale: f64) -> f64 {
        match self {
            Desktop::Points => 1.0,
            Desktop::Physical => scale,
        }
    }
}

/// Where a Swarm window opens: its size, and its position when the
/// remembered one is still on a screen (else the system places it).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    pub width: f64,
    pub height: f64,
    pub position: Option<(f64, f64)>,
}

/// The Swarm window label of `tab_id`, or None when the id cannot name a window.
pub fn swarm_window_label(tab_id: &str) -> Option<String> {
    let label = format!("{SWARM_LABEL_PREFIX}{tab_id}");
    (!tab_id.is_empty() && crate::windows::valid_window_label(&label)).then_some(label)
}

/// The tab a Swarm window label is for.
pub fn swarm_tab_of(label: &str) -> Option<&str> {
    label
        .strip_prefix(SWARM_LABEL_PREFIX)
        .filter(|tab| !tab.is_empty())
}

/// Whether `label` is a Swarm window (not an account window).
pub fn is_swarm_window(label: &str) -> bool {
    swarm_tab_of(label).is_some()
}

/// The account window a Swarm window belongs to: the window of its tab.
/// `tabs` are the open tabs as (tab id, window id).
pub fn owner_window<'a>(
    tabs: impl IntoIterator<Item = (&'a str, &'a str)>,
    label: &str,
) -> Option<String> {
    let tab_id = swarm_tab_of(label)?;
    tabs.into_iter()
        .find(|(id, _)| *id == tab_id)
        .map(|(_, window)| {
            if window.trim().is_empty() {
                crate::store::MAIN_WINDOW_ID.to_string()
            } else {
                window.to_string()
            }
        })
}

/// The Swarm windows among `open_labels` that belong to `tab_ids`.
pub fn swarm_windows_for<'a>(
    open_labels: impl IntoIterator<Item = &'a str>,
    tab_ids: &[String],
) -> Vec<String> {
    open_labels
        .into_iter()
        .filter(|label| swarm_tab_of(label).is_some_and(|tab| tab_ids.iter().any(|id| id == tab)))
        .map(str::to_string)
        .collect()
}

/// How many account windows other than `closing` are open (Swarm windows do not count).
pub fn other_account_windows<'a>(
    open_labels: impl IntoIterator<Item = &'a str>,
    closing: &str,
) -> usize {
    open_labels
        .into_iter()
        .filter(|label| *label != closing && !is_swarm_window(label))
        .count()
}

/// Where a Swarm window opens, from the remembered bounds and the monitors:
/// the size in logical px, the position in `desktop` units. Sizes are clamped;
/// a position off every screen, or kept without its scale, is dropped.
pub fn swarm_geometry(
    remembered: Option<Bounds>,
    monitors: &[Monitor],
    desktop: Desktop,
) -> Geometry {
    let fallback = Geometry {
        width: DEFAULT_SIZE.0,
        height: DEFAULT_SIZE.1,
        position: None,
    };
    let Some(r) = remembered else {
        return fallback;
    };
    if ![r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()) {
        return fallback;
    }
    let width = r.width.clamp(MIN_SIZE.0, MAX_SIDE);
    let height = r.height.clamp(MIN_SIZE.1, MAX_SIDE);
    let scale = match r.scale {
        None => {
            return Geometry {
                width,
                height,
                position: None,
            }
        }
        Some(scale) if scale.is_finite() && scale > 0.0 => scale,
        Some(_) => return fallback,
    };
    // Physical px to desktop units: points divide by the window's own scale.
    let (x, y) = match desktop {
        Desktop::Points => (r.x / scale, r.y / scale),
        Desktop::Physical => (r.x, r.y),
    };
    let grab = desktop.per_logical_px(scale);
    let (gx, gy) = (x + GRAB_POINT.0 * grab, y + GRAB_POINT.1 * grab);
    let on_screen = monitors
        .iter()
        .map(|m| desktop.rect(m))
        .any(|s| gx >= s.x && gx < s.x + s.width && gy >= s.y && gy < s.y + s.height);
    Geometry {
        width,
        height,
        position: on_screen.then_some((x, y)),
    }
}

/// The monitors, as tao reports them.
fn monitors(app: &AppHandle) -> Vec<Monitor> {
    app.available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|m| Monitor {
            x: f64::from(m.position().x),
            y: f64::from(m.position().y),
            width: f64::from(m.size().width),
            height: f64::from(m.size().height),
            scale: m.scale_factor(),
        })
        .collect()
}

/// The window title of a tab's Swarm window.
pub fn swarm_window_title(tab_label: &str) -> String {
    format!("Swarm · {tab_label}")
}

/// What opening and closing Swarm windows needs from the app: the open tabs and
/// the windows. The app is one; tests use a desktop in memory.
pub(crate) trait SwarmHost {
    /// The open tab's label, or None when the tab is closed.
    fn tab_label(&self, tab_id: &str) -> Option<String>;
    fn has_window(&self, label: &str) -> bool;
    /// Unminimize, show and focus the window.
    fn focus(&self, label: &str) -> Result<(), String>;
    /// Build the window. Some(place): it was built hidden and waits for [`SwarmHost::show_at`].
    fn build(
        &self,
        label: &str,
        tab_id: &str,
        title: &str,
        bounds: Option<Bounds>,
    ) -> Result<Option<(f64, f64)>, String>;
    /// Move a window built hidden to `at` (physical px), then show and focus it.
    fn show_at(&self, label: &str, at: (f64, f64)) -> Result<(), String>;
    fn destroy(&self, label: &str);
    fn window_labels(&self) -> Vec<String>;
}

/// The Swarm windows being opened right now, by label, and the wait for one to finish.
static OPENING: Mutex<Vec<String>> = Mutex::new(Vec::new());
static OPENED: Condvar = Condvar::new();

/// Holds a label in [`OPENING`]; dropping it (on every path) lets the next opener in.
struct OpeningGuard(String);

impl OpeningGuard {
    /// Wait until no one else is opening `label`, then hold it.
    fn take(label: &str) -> Self {
        let mut opening = OPENING.lock().unwrap_or_else(|e| e.into_inner());
        while opening.iter().any(|l| l == label) {
            opening = OPENED.wait(opening).unwrap_or_else(|e| e.into_inner());
        }
        opening.push(label.to_string());
        OpeningGuard(label.to_string())
    }
}

impl Drop for OpeningGuard {
    fn drop(&mut self) {
        let mut opening = OPENING.lock().unwrap_or_else(|e| e.into_inner());
        opening.retain(|l| l != &self.0);
        OPENED.notify_all();
    }
}

#[cfg(test)]
fn opening_now(label: &str) -> bool {
    OPENING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|l| l == label)
}

/// Open `tab_id`'s Swarm window, or focus it when it is open. One opener per
/// label at a time: a second call waits, then finds the window and focuses it.
/// A tab closed while its window was being built takes the window with it.
pub(crate) fn open_with<H: SwarmHost + ?Sized>(
    host: &H,
    tab_id: &str,
    bounds: Option<Bounds>,
) -> Result<String, String> {
    let label = swarm_window_label(tab_id)
        .ok_or_else(|| "That tab cannot have a Swarm window.".to_string())?;
    let _guard = OpeningGuard::take(&label);
    let tab_label = host
        .tab_label(tab_id)
        .ok_or_else(|| "That tab is closed.".to_string())?;
    if host.has_window(&label) {
        host.focus(&label)?;
        return Ok(label);
    }
    let hidden_at = host.build(&label, tab_id, &swarm_window_title(&tab_label), bounds)?;
    if host.tab_label(tab_id).is_none() {
        host.destroy(&label);
        return Err("That tab is closed.".to_string());
    }
    // A window built hidden that cannot be shown goes: else the next open would focus a window nobody sees.
    if let Some(at) = hidden_at {
        if let Err(err) = host.show_at(&label, at) {
            host.destroy(&label);
            return Err(err);
        }
    }
    Ok(label)
}

/// Open `tab_id`'s Swarm window, or focus it when it is open already. `bounds`
/// is the size and position the page remembered ([`Bounds`]). Returns the label.
#[tauri::command]
pub async fn open_swarm_window(
    app: AppHandle,
    tab_id: String,
    bounds: Option<Bounds>,
) -> Result<String, String> {
    // Off the main thread: the build hands itself to the main thread and waits.
    tauri::async_runtime::spawn_blocking(move || open_with(&app, &tab_id, bounds))
        .await
        .map_err(|err| err.to_string())?
}

impl SwarmHost for AppHandle {
    fn tab_label(&self, tab_id: &str) -> Option<String> {
        let state = self.try_state::<Mutex<StateStore>>()?;
        let state = state.lock().ok()?;
        state
            .data
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.label.clone())
    }

    fn has_window(&self, label: &str) -> bool {
        self.get_webview_window(label).is_some()
    }

    fn focus(&self, label: &str) -> Result<(), String> {
        let window = self
            .get_webview_window(label)
            .ok_or_else(|| "That window is closed.".to_string())?;
        let _ = window.unminimize();
        let _ = window.show();
        window.set_focus().map_err(|err| err.to_string())
    }

    fn build(
        &self,
        label: &str,
        tab_id: &str,
        title: &str,
        bounds: Option<Bounds>,
    ) -> Result<Option<(f64, f64)>, String> {
        let desktop = Desktop::HOST;
        let geometry = swarm_geometry(bounds, &monitors(self), desktop);
        let url = format!("index.html?swarm={tab_id}");
        let builder =
            tauri::WebviewWindowBuilder::new(self, label, tauri::WebviewUrl::App(url.into()))
                .title(title)
                .inner_size(geometry.width, geometry.height)
                .min_inner_size(MIN_SIZE.0, MIN_SIZE.1)
                // As every window: only the app origin loads.
                .on_navigation(|url| {
                    crate::windows::navigation_allowed(url.as_str(), crate::windows::DEV_ORIGIN)
                });
        match (geometry.position, desktop) {
            // The builder's position is logical; on macOS that is the point.
            (Some((x, y)), Desktop::Points) => {
                builder
                    .position(x, y)
                    .build()
                    .map_err(|err| err.to_string())?;
                Ok(None)
            }
            // Elsewhere a logical position is turned to physical px by the first monitor whose own scale puts it
            // inside, which can be the wrong one: the window is built hidden, then `show_at` moves it in physical
            // px and shows it.
            (Some(at), Desktop::Physical) => {
                builder
                    .visible(false)
                    .build()
                    .map_err(|err| err.to_string())?;
                Ok(Some(at))
            }
            (None, _) => {
                builder.build().map_err(|err| err.to_string())?;
                Ok(None)
            }
        }
    }

    fn show_at(&self, label: &str, (x, y): (f64, f64)) -> Result<(), String> {
        let window = self
            .get_webview_window(label)
            .ok_or_else(|| "That window is closed.".to_string())?;
        let _ = window.set_position(tauri::PhysicalPosition::new(
            x.round() as i32,
            y.round() as i32,
        ));
        window.show().map_err(|err| err.to_string())?;
        let _ = window.set_focus();
        Ok(())
    }

    fn destroy(&self, label: &str) {
        if let Some(window) = self.get_webview_window(label) {
            let _ = window.destroy();
        }
    }

    fn window_labels(&self) -> Vec<String> {
        self.webview_windows().into_keys().collect()
    }
}

/// Close the Swarm windows of `tab_ids` (their tab closed, or its window did).
pub(crate) fn close_swarm_windows<H: SwarmHost + ?Sized>(host: &H, tab_ids: &[String]) {
    let labels = host.window_labels();
    for label in swarm_windows_for(labels.iter().map(String::as_str), tab_ids) {
        host.destroy(&label);
    }
}

/// `close_tab`'s step: the closed tab's Swarm window goes with it.
pub(crate) fn after_tab_closed<H: SwarmHost + ?Sized>(host: &H, tab_id: &str) {
    close_swarm_windows(host, &[tab_id.to_string()]);
}

/// `on_window_destroyed`'s first step. A Swarm window: true, nothing else to do
/// (it holds no tabs and is never saved). An account window: its tabs' Swarm
/// windows close, and false (the rest of the hook runs).
pub(crate) fn after_window_destroyed<H: SwarmHost + ?Sized>(
    host: &H,
    label: &str,
    tab_ids: &[String],
) -> bool {
    if is_swarm_window(label) {
        return true;
    }
    close_swarm_windows(host, tab_ids);
    false
}

/// The account window whose context a window's page uses: its own, or for a
/// Swarm window its tab's window (None when that tab is gone).
pub fn context_window(state: &StateStore, label: &str) -> Option<String> {
    if !is_swarm_window(label) {
        return Some(label.to_string());
    }
    owner_window(
        state
            .data
            .tabs
            .iter()
            .map(|tab| (tab.id.as_str(), tab.window_id.as_str())),
        label,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swarm_pop_out_one_window_per_tab() {
        // One label per tab: popping the same tab out again finds (and focuses) the same window.
        let first = swarm_window_label("tab_19a2b3c4d5e").unwrap();
        assert_eq!(first, "swarm-tab_19a2b3c4d5e");
        assert_eq!(swarm_window_label("tab_19a2b3c4d5e").unwrap(), first);
        assert_ne!(swarm_window_label("tab_2").unwrap(), first);
        assert_eq!(swarm_tab_of(&first), Some("tab_19a2b3c4d5e"));
        assert!(is_swarm_window(&first));
        // Not an account window, and an id that cannot name a window gets none.
        assert!(!is_swarm_window("main"));
        assert!(!is_swarm_window("win-2"));
        assert!(!is_swarm_window("swarm-"));
        assert_eq!(swarm_window_label(""), None);
        assert_eq!(swarm_window_label("tab/../x"), None);
        assert_eq!(swarm_window_label(&"x".repeat(80)), None);
    }

    #[test]
    fn swarm_pop_out_closes_with_tab() {
        let open = ["main", "win-2", "swarm-tab_1", "swarm-tab_2", "swarm-tab_3"];
        // Closing tab_2 closes its Swarm window only.
        assert_eq!(
            swarm_windows_for(open, &["tab_2".to_string()]),
            ["swarm-tab_2"]
        );
        // Closing a window closes the Swarm windows of all its tabs.
        assert_eq!(
            swarm_windows_for(open, &["tab_1".to_string(), "tab_3".to_string()]),
            ["swarm-tab_1", "swarm-tab_3"]
        );
        assert!(swarm_windows_for(open, &["tab_9".to_string()]).is_empty());
        assert!(swarm_windows_for(open, &[]).is_empty());
        // A Swarm window left open does not keep a closing window in the restore list.
        assert_eq!(other_account_windows(["main", "swarm-tab_1"], "main"), 0);
        assert_eq!(
            other_account_windows(["main", "win-2", "swarm-tab_1"], "main"),
            1
        );
    }

    #[test]
    fn swarm_window_uses_its_tabs_window() {
        let tabs = [("tab_1", ""), ("tab_2", "win-2")];
        assert_eq!(owner_window(tabs, "swarm-tab_1").as_deref(), Some("main"));
        assert_eq!(owner_window(tabs, "swarm-tab_2").as_deref(), Some("win-2"));
        assert_eq!(owner_window(tabs, "swarm-tab_9"), None);
        assert_eq!(owner_window(tabs, "win-2"), None);
    }

    /// A monitor at scale 1 (Windows desktop px are logical px there).
    const fn monitor(x: f64, y: f64, width: f64, height: f64, scale: f64) -> Monitor {
        Monitor {
            x,
            y,
            width,
            height,
            scale,
        }
    }

    const SCREEN: Monitor = monitor(0.0, 0.0, 1728.0, 1117.0, 1.0);

    #[test]
    fn swarm_pop_out_position_remembered() {
        let kept = Bounds {
            x: 900.0,
            y: 40.0,
            width: 820.0,
            height: 1000.0,
            scale: Some(1.0),
        };
        for desktop in [Desktop::Points, Desktop::Physical] {
            // On a screen: the size and the position come back.
            assert_eq!(
                swarm_geometry(Some(kept), &[SCREEN], desktop),
                Geometry {
                    width: 820.0,
                    height: 1000.0,
                    position: Some((900.0, 40.0)),
                }
            );
            // On a second screen to the left (negative x) too.
            let left = Monitor {
                x: -1920.0,
                ..SCREEN
            };
            let there = Bounds { x: -1500.0, ..kept };
            assert_eq!(
                swarm_geometry(Some(there), &[SCREEN, left], desktop).position,
                Some((-1500.0, 40.0))
            );
            // That screen gone: the size stays, the system places the window.
            let gone = swarm_geometry(Some(there), &[SCREEN], desktop);
            assert_eq!(
                (gone.width, gone.height, gone.position),
                (820.0, 1000.0, None)
            );
            // Nothing remembered, or nonsense: the default size, no position.
            let fresh = Geometry {
                width: DEFAULT_SIZE.0,
                height: DEFAULT_SIZE.1,
                position: None,
            };
            assert_eq!(swarm_geometry(None, &[SCREEN], desktop), fresh);
            for bad in [
                Bounds {
                    width: f64::NAN,
                    ..kept
                },
                Bounds {
                    scale: Some(f64::NAN),
                    ..kept
                },
            ] {
                assert_eq!(swarm_geometry(Some(bad), &[SCREEN], desktop), fresh);
            }
            // Too small or too big is clamped.
            let tiny = swarm_geometry(
                Some(Bounds {
                    width: 10.0,
                    height: 10.0,
                    ..kept
                }),
                &[SCREEN],
                desktop,
            );
            assert_eq!((tiny.width, tiny.height), MIN_SIZE);
            let huge = swarm_geometry(Some(Bounds { width: 1e9, ..kept }), &[SCREEN], desktop);
            assert_eq!(huge.width, MAX_SIDE);
        }
    }

    /// dcv2-015: monitors with different scales. Windows (and Linux) place windows in physical px, macOS in points
    /// (a monitor's physical px over its own scale); a position divided by its own monitor's scale can name a spot
    /// on two monitors at once, so the kept position is physical px plus the window's scale.
    #[test]
    fn swarm_window_placement_mixed_dpi() {
        // Windows: a 1080p monitor at 100% and, to its right, a 4K one at 200%.
        let monitors = [
            monitor(0.0, 0.0, 1920.0, 1080.0, 1.0),
            monitor(1920.0, 0.0, 3840.0, 2160.0, 2.0),
        ];
        assert_eq!(
            Desktop::Physical.rect(&monitors[1]),
            Rect {
                x: 1920.0,
                y: 0.0,
                width: 3840.0,
                height: 2160.0,
            }
        );
        // A window on the 4K monitor, at physical (2000, 100): it opens there, not at (1000, 50) on the 1080p one
        // (2000 / 2 = 1000 is inside both monitors' own-scale rects).
        let on_4k = Bounds {
            x: 2000.0,
            y: 100.0,
            width: 800.0,
            height: 600.0,
            scale: Some(2.0),
        };
        let at = swarm_geometry(Some(on_4k), &monitors, Desktop::Physical);
        assert_eq!(at.position, Some((2000.0, 100.0)));
        assert_eq!(
            (at.width, at.height),
            (800.0, 600.0),
            "the size stays logical"
        );
        // Past the 4K monitor's right edge (5760 physical): off every screen.
        let off = Bounds { x: 5760.0, ..on_4k };
        assert_eq!(
            swarm_geometry(Some(off), &monitors, Desktop::Physical).position,
            None
        );
        // The grab point is logical: 48 px from the left edge is 96 physical px at 200%.
        let edge = Bounds {
            x: 5760.0 - 90.0,
            ..on_4k
        };
        assert_eq!(
            swarm_geometry(Some(edge), &monitors, Desktop::Physical).position,
            None
        );

        // macOS: a Retina screen (200%) and, to its right, an external one at 100%, in points.
        let monitors = [
            monitor(0.0, 0.0, 3456.0, 2234.0, 2.0),
            monitor(1728.0, 0.0, 1920.0, 1080.0, 1.0),
        ];
        assert_eq!(
            Desktop::Points.rect(&monitors[0]),
            Rect {
                x: 0.0,
                y: 0.0,
                width: 1728.0,
                height: 1117.0,
            }
        );
        // tao reports a monitor's position as its points times its own scale: (1728, 0) points at 100%.
        assert_eq!(Desktop::Points.rect(&monitors[1]).x, 1728.0);
        // A window on the external screen at (2000, 50) points, kept at its scale 1: (2000, 50) points.
        let external = Bounds {
            x: 2000.0,
            y: 50.0,
            width: 800.0,
            height: 600.0,
            scale: Some(1.0),
        };
        assert_eq!(
            swarm_geometry(Some(external), &monitors, Desktop::Points).position,
            Some((2000.0, 50.0))
        );
        // A window on the Retina screen at (300, 40) points, kept as physical (600, 80) at scale 2.
        let retina = Bounds {
            x: 600.0,
            y: 80.0,
            scale: Some(2.0),
            ..external
        };
        assert_eq!(
            swarm_geometry(Some(retina), &monitors, Desktop::Points).position,
            Some((300.0, 40.0))
        );

        // Kept by an older build (no scale): its position cannot be trusted; the size still is.
        let old = Bounds {
            scale: None,
            ..on_4k
        };
        for desktop in [Desktop::Points, Desktop::Physical] {
            let g = swarm_geometry(Some(old), &monitors, desktop);
            assert_eq!((g.width, g.height, g.position), (800.0, 600.0, None));
        }
    }

    /// A desktop in memory: open tabs, open windows, and what was done to them.
    #[derive(Default)]
    struct FakeHost {
        tabs: Mutex<Vec<(String, String)>>,
        windows: Mutex<Vec<String>>,
        builds: Mutex<usize>,
        focused: Mutex<Vec<String>>,
        destroyed: Mutex<Vec<String>>,
        build_ms: u64,
        fail_build: Mutex<bool>,
        close_tab_while_building: bool,
        /// Build hidden, to be shown at this place (Windows and Linux with a kept place).
        hidden_at: Option<(f64, f64)>,
        fail_show: Mutex<bool>,
        shown: Mutex<Vec<(String, (f64, f64))>>,
    }

    impl FakeHost {
        fn with_tab(tab: &str) -> Self {
            let host = FakeHost::default();
            host.tabs
                .lock()
                .unwrap()
                .push((tab.into(), "Claude · app".into()));
            host
        }
    }

    impl SwarmHost for FakeHost {
        fn tab_label(&self, tab_id: &str) -> Option<String> {
            let tabs = self.tabs.lock().unwrap();
            tabs.iter()
                .find(|(id, _)| id == tab_id)
                .map(|(_, l)| l.clone())
        }
        fn has_window(&self, label: &str) -> bool {
            self.windows.lock().unwrap().iter().any(|w| w == label)
        }
        fn focus(&self, label: &str) -> Result<(), String> {
            self.focused.lock().unwrap().push(label.into());
            Ok(())
        }
        fn build(
            &self,
            label: &str,
            tab_id: &str,
            _title: &str,
            _bounds: Option<Bounds>,
        ) -> Result<Option<(f64, f64)>, String> {
            std::thread::sleep(std::time::Duration::from_millis(self.build_ms));
            if *self.fail_build.lock().unwrap() {
                return Err("no window".into());
            }
            if self.close_tab_while_building {
                self.tabs.lock().unwrap().retain(|(id, _)| id != tab_id);
            }
            *self.builds.lock().unwrap() += 1;
            self.windows.lock().unwrap().push(label.into());
            Ok(self.hidden_at)
        }
        fn show_at(&self, label: &str, at: (f64, f64)) -> Result<(), String> {
            if *self.fail_show.lock().unwrap() {
                return Err("show failed".into());
            }
            self.shown.lock().unwrap().push((label.into(), at));
            Ok(())
        }
        fn destroy(&self, label: &str) {
            self.destroyed.lock().unwrap().push(label.into());
            self.windows.lock().unwrap().retain(|w| w != label);
        }
        fn window_labels(&self) -> Vec<String> {
            self.windows.lock().unwrap().clone()
        }
    }

    /// dcv2-015 review: a window built hidden whose show fails is destroyed, so the next open builds a new one
    /// instead of focusing a window nobody can see.
    #[test]
    fn a_failed_show_leaves_no_hidden_window() {
        let host = FakeHost {
            hidden_at: Some((2000.0, 100.0)),
            ..FakeHost::with_tab("tab_hidden")
        };
        *host.fail_show.lock().unwrap() = true;
        assert_eq!(
            open_with(&host, "tab_hidden", None).unwrap_err(),
            "show failed"
        );
        assert!(host.window_labels().is_empty());
        assert_eq!(*host.destroyed.lock().unwrap(), ["swarm-tab_hidden"]);
        assert!(!opening_now("swarm-tab_hidden"));
        // The next open builds again and shows it at its place.
        *host.fail_show.lock().unwrap() = false;
        assert_eq!(
            open_with(&host, "tab_hidden", None).unwrap(),
            "swarm-tab_hidden"
        );
        assert_eq!(*host.builds.lock().unwrap(), 2);
        assert!(host.focused.lock().unwrap().is_empty());
        assert_eq!(
            *host.shown.lock().unwrap(),
            [("swarm-tab_hidden".to_string(), (2000.0, 100.0))]
        );
        // A tab closed while its hidden window was built: destroyed, never shown.
        let host = FakeHost {
            hidden_at: Some((2000.0, 100.0)),
            close_tab_while_building: true,
            ..FakeHost::with_tab("tab_gone_hidden")
        };
        assert!(open_with(&host, "tab_gone_hidden", None).is_err());
        assert!(host.window_labels().is_empty());
        assert!(host.shown.lock().unwrap().is_empty());
    }

    #[test]
    fn swarm_pop_out_one_window_per_tab_focuses_the_open_one() {
        let host = FakeHost::with_tab("tab_focus");
        assert_eq!(
            open_with(&host, "tab_focus", None).unwrap(),
            "swarm-tab_focus"
        );
        assert_eq!(*host.builds.lock().unwrap(), 1);
        // Again: the same window is focused, none is built.
        assert_eq!(
            open_with(&host, "tab_focus", None).unwrap(),
            "swarm-tab_focus"
        );
        assert_eq!(*host.builds.lock().unwrap(), 1);
        assert_eq!(*host.focused.lock().unwrap(), ["swarm-tab_focus"]);
        // A closed tab gets no window.
        assert_eq!(
            open_with(&host, "tab_gone", None).unwrap_err(),
            "That tab is closed."
        );
    }

    #[test]
    fn swarm_pop_out_two_calls_at_once_make_one_window() {
        let host = std::sync::Arc::new(FakeHost {
            build_ms: 80,
            ..FakeHost::with_tab("tab_race")
        });
        let calls: Vec<_> = (0..2)
            .map(|_| {
                let host = host.clone();
                std::thread::spawn(move || open_with(host.as_ref(), "tab_race", None))
            })
            .collect();
        for call in calls {
            assert_eq!(call.join().unwrap().unwrap(), "swarm-tab_race");
        }
        assert_eq!(*host.builds.lock().unwrap(), 1);
        assert_eq!(host.window_labels(), ["swarm-tab_race"]);
        assert!(!opening_now("swarm-tab_race"));
    }

    #[test]
    fn swarm_pop_out_a_failed_build_releases_the_guard() {
        let host = FakeHost::with_tab("tab_fail");
        *host.fail_build.lock().unwrap() = true;
        assert_eq!(open_with(&host, "tab_fail", None).unwrap_err(), "no window");
        assert!(!opening_now("swarm-tab_fail"));
        *host.fail_build.lock().unwrap() = false;
        assert_eq!(
            open_with(&host, "tab_fail", None).unwrap(),
            "swarm-tab_fail"
        );
    }

    #[test]
    fn swarm_pop_out_tab_closed_while_opening_leaves_no_window() {
        let host = FakeHost {
            close_tab_while_building: true,
            ..FakeHost::with_tab("tab_orphan")
        };
        assert_eq!(
            open_with(&host, "tab_orphan", None).unwrap_err(),
            "That tab is closed."
        );
        assert_eq!(*host.destroyed.lock().unwrap(), ["swarm-tab_orphan"]);
        assert!(host.window_labels().is_empty());
        assert!(!opening_now("swarm-tab_orphan"));
    }

    #[test]
    fn swarm_pop_out_closes_with_tab_hooks() {
        let host = FakeHost::default();
        host.windows.lock().unwrap().extend(
            ["main", "win-2", "swarm-tab_1", "swarm-tab_2", "swarm-tab_3"].map(String::from),
        );
        // close_tab: that tab's Swarm window only.
        after_tab_closed(&host, "tab_2");
        assert_eq!(*host.destroyed.lock().unwrap(), ["swarm-tab_2"]);
        // An account window destroyed: its tabs' Swarm windows; the rest of the hook runs.
        assert!(!after_window_destroyed(
            &host,
            "win-2",
            &["tab_1".into(), "tab_3".into()]
        ));
        assert_eq!(
            *host.destroyed.lock().unwrap(),
            ["swarm-tab_2", "swarm-tab_1", "swarm-tab_3"]
        );
        assert_eq!(host.window_labels(), ["main", "win-2"]);
        // A Swarm window destroyed: nothing else to do (no tabs, never saved).
        assert!(after_window_destroyed(&host, "swarm-tab_9", &[]));
        assert_eq!(host.destroyed.lock().unwrap().len(), 3);
    }

    #[test]
    fn swarm_window_title_names_the_tab() {
        assert_eq!(swarm_window_title("Claude · app"), "Swarm · Claude · app");
    }
}
