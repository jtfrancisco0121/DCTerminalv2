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
use std::sync::Mutex;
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

/// A window's place on the desktop, in logical px.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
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

/// Where a Swarm window opens, from the remembered bounds and the screens
/// (both logical px). Sizes are clamped; a position off every screen is dropped.
pub fn swarm_geometry(remembered: Option<Rect>, screens: &[Rect]) -> Geometry {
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
    let (gx, gy) = (r.x + GRAB_POINT.0, r.y + GRAB_POINT.1);
    let on_screen = screens
        .iter()
        .any(|s| gx >= s.x && gx < s.x + s.width && gy >= s.y && gy < s.y + s.height);
    Geometry {
        width,
        height,
        position: on_screen.then_some((r.x, r.y)),
    }
}

/// The screens, in logical px.
fn screens(app: &AppHandle) -> Vec<Rect> {
    app.available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|m| {
            let scale = m.scale_factor().max(0.1);
            Rect {
                x: f64::from(m.position().x) / scale,
                y: f64::from(m.position().y) / scale,
                width: f64::from(m.size().width) / scale,
                height: f64::from(m.size().height) / scale,
            }
        })
        .collect()
}

/// The window title of a tab's Swarm window.
pub fn swarm_window_title(tab_label: &str) -> String {
    format!("Swarm · {tab_label}")
}

/// Open `tab_id`'s Swarm window, or focus it when it is open already. `bounds`
/// is the size and position the page remembered (logical px). Returns the label.
#[tauri::command]
pub async fn open_swarm_window(
    app: AppHandle,
    tab_id: String,
    bounds: Option<Rect>,
) -> Result<String, String> {
    let label = swarm_window_label(&tab_id)
        .ok_or_else(|| "That tab cannot have a Swarm window.".to_string())?;
    let tab_label = {
        let state = app
            .try_state::<Mutex<StateStore>>()
            .ok_or_else(|| "state is not ready".to_string())?;
        let state = state.lock().map_err(|err| err.to_string())?;
        state
            .data
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.label.clone())
            .ok_or_else(|| "That tab is closed.".to_string())?
    };
    if let Some(window) = app.get_webview_window(&label) {
        let _ = window.unminimize();
        let _ = window.show();
        window.set_focus().map_err(|err| err.to_string())?;
        return Ok(label);
    }
    let geometry = swarm_geometry(bounds, &screens(&app));
    let app_for_build = app.clone();
    let label_for_build = label.clone();
    tauri::async_runtime::spawn_blocking(move || {
        build(
            &app_for_build,
            &label_for_build,
            &tab_id,
            &swarm_window_title(&tab_label),
            geometry,
        )
    })
    .await
    .map_err(|err| err.to_string())??;
    Ok(label)
}

fn build(
    app: &AppHandle,
    label: &str,
    tab_id: &str,
    title: &str,
    geometry: Geometry,
) -> Result<(), String> {
    if app.get_webview_window(label).is_some() {
        return Ok(());
    }
    let url = format!("index.html?swarm={tab_id}");
    let builder = tauri::WebviewWindowBuilder::new(app, label, tauri::WebviewUrl::App(url.into()))
        .title(title)
        .inner_size(geometry.width, geometry.height)
        .min_inner_size(MIN_SIZE.0, MIN_SIZE.1)
        // As every window: only the app origin loads.
        .on_navigation(|url| {
            crate::windows::navigation_allowed(url.as_str(), crate::windows::DEV_ORIGIN)
        });
    let builder = match geometry.position {
        Some((x, y)) => builder.position(x, y),
        None => builder,
    };
    builder.build().map_err(|err| err.to_string())?;
    Ok(())
}

/// Close the Swarm windows of `tab_ids` (their tab closed, or its window did).
pub fn close_swarm_windows(app: &AppHandle, tab_ids: &[String]) {
    let windows = app.webview_windows();
    for label in swarm_windows_for(windows.keys().map(String::as_str), tab_ids) {
        if let Some(window) = windows.get(&label) {
            let _ = window.destroy();
        }
    }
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

    const SCREEN: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 1728.0,
        height: 1117.0,
    };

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

    #[test]
    fn swarm_pop_out_position_remembered() {
        let kept = Rect {
            x: 900.0,
            y: 40.0,
            width: 820.0,
            height: 1000.0,
        };
        // On a screen: the size and the position come back.
        assert_eq!(
            swarm_geometry(Some(kept), &[SCREEN]),
            Geometry {
                width: 820.0,
                height: 1000.0,
                position: Some((900.0, 40.0)),
            }
        );
        // On a second screen to the left (negative x) too.
        let left = Rect {
            x: -1920.0,
            ..SCREEN
        };
        let there = Rect { x: -1500.0, ..kept };
        assert_eq!(
            swarm_geometry(Some(there), &[SCREEN, left]).position,
            Some((-1500.0, 40.0))
        );
        // That screen gone: the size stays, the system places the window.
        let gone = swarm_geometry(Some(there), &[SCREEN]);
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
        assert_eq!(swarm_geometry(None, &[SCREEN]), fresh);
        assert_eq!(
            swarm_geometry(
                Some(Rect {
                    width: f64::NAN,
                    ..kept
                }),
                &[SCREEN]
            ),
            fresh
        );
        // Too small or too big is clamped.
        let tiny = swarm_geometry(
            Some(Rect {
                width: 10.0,
                height: 10.0,
                ..kept
            }),
            &[SCREEN],
        );
        assert_eq!((tiny.width, tiny.height), MIN_SIZE);
        let huge = swarm_geometry(Some(Rect { width: 1e9, ..kept }), &[SCREEN]);
        assert_eq!(huge.width, MAX_SIDE);
    }

    #[test]
    fn swarm_window_title_names_the_tab() {
        assert_eq!(swarm_window_title("Claude · app"), "Swarm · Claude · app");
    }
}
