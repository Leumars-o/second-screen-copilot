//! CR-26: the on-screen overlay, a second place for answer cards besides the phone.
//!
//! The window is an `NSPanel` (via `tauri-nspanel`) that:
//! - never activates the app or takes key/main status (non-activating panel; it is shown with
//!   `orderFrontRegardless`), so the app being used (Zoom, a browser) keeps keyboard focus and
//!   its page never sees a blur;
//! - floats at status-bar level on every Space, including over full-screen apps, and stays out
//!   of ⌘Tab, ⌘\` and Mission Control;
//! - is click-through: clicks, scrolls and the cursor shape all belong to the app underneath.
//!   Holding ⌥ alone makes it interactive (drag to move, scroll its history); releasing ⌥ makes
//!   it click-through again;
//! - is excluded from screen capture (`sharingType = .none`) and from the accessibility tree.
//!
//! Exclusion from capture is not taken on trust: the first time the overlay is shown, it draws a
//! marker and the agent captures that spot through ScreenCaptureKit ([`magenta_fraction`]). Only
//! when the marker is absent from the capture is the overlay "live" and gets answers
//! ([`ssc_pipeline::display`]); otherwise answers stay on the phone and the overlay says why.

use serde::Serialize;
use ssc_core::config::Overlay;
use ssc_pipeline::display::DisplayState;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};

pub const LABEL: &str = "overlay";
/// The native probe square drawn at the panel's top-left during the self-test, in points.
pub const PROBE_PT: i32 = 24;
/// Default gap below the top of the main display (clears the menu bar and notch).
const TOP_GAP_PT: f64 = 44.0;

/// Outcome of the capture self-test (once per agent run).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum SelfTest {
    /// Not run yet (the overlay hasn't been shown).
    Pending,
    Running,
    /// The capture did not contain the overlay: safe on a whole-screen share.
    Hidden,
    /// The capture contained the overlay: a screen share would show it.
    Visible,
    /// Could not tell (no Screen Recording permission, capture error, ambiguous pixels).
    Unknown(String),
}

/// Verdict from the share of probe pixels that came back magenta.
pub fn verdict(fraction: f64) -> SelfTest {
    if fraction >= 0.5 {
        SelfTest::Visible
    } else if fraction <= 0.05 {
        SelfTest::Hidden
    } else {
        SelfTest::Unknown(format!("{:.0}% of the probe was captured", fraction * 100.0))
    }
}

/// Final verdict. "Hidden" needs both proofs: the capture found no probe AND the window is set to
/// `sharingType == none`. A capture that saw nothing on a window that isn't protected means the
/// probe never reached the screen; that's not evidence of hiding, so it can't count as Hidden.
pub fn judge(capture: Result<f64, String>, protected: Option<bool>) -> SelfTest {
    match (capture.map(verdict), protected) {
        (Err(e), _) => SelfTest::Unknown(e),
        (Ok(SelfTest::Hidden), Some(true)) => SelfTest::Hidden,
        (Ok(SelfTest::Hidden), Some(false)) => SelfTest::Unknown("capture protection is off on the window".into()),
        (Ok(SelfTest::Hidden), None) => SelfTest::Unknown("couldn't read the window's capture setting".into()),
        (Ok(v), _) => v,
    }
}

/// Share of pixels (RGB, 3 bytes each) that are the probe's pure magenta (#FF00FF).
pub fn magenta_fraction(rgb: &[u8]) -> f64 {
    let px = rgb.len() / 3;
    if px == 0 {
        return 0.0;
    }
    let hits = rgb.chunks_exact(3).filter(|p| p[0] > 220 && p[1] < 40 && p[2] > 220).count();
    hits as f64 / px as f64
}

/// Top-left of the default spot: centred horizontally on the display, just under its top edge.
/// Inputs in points: display origin and width, panel width.
pub fn default_position(display_x: f64, display_y: f64, display_w: f64, panel_w: f64) -> (i32, i32) {
    let x = display_x + ((display_w - panel_w) / 2.0).max(0.0);
    (x.round() as i32, (display_y + TOP_GAP_PT).round() as i32)
}

/// Is a saved position still usable? Its top bar's centre (where it is dragged from) must be
/// on a connected display, so a monitor unplugged since it was saved can't leave the overlay,
/// and the answers routed to it, off-screen. Displays are `(x, y, w, h)` in points.
pub fn on_a_display(pos: (i32, i32), panel_w: u32, displays: &[(f64, f64, f64, f64)]) -> bool {
    let (px, py) = (pos.0 as f64 + panel_w as f64 / 2.0, pos.1 as f64 + 10.0);
    displays.iter().any(|&(x, y, w, h)| px >= x && px < x + w && py >= y && py < y + h)
}

/// Is ⌥ the only modifier held? (⌥⇧O etc. must not make the panel interactive.)
pub fn option_alone(option: bool, shift: bool, control: bool, command: bool) -> bool {
    option && !shift && !control && !command
}

/// Overlay runtime state, managed by Tauri.
pub struct OverlayCtl {
    pub display: Arc<DisplayState>,
    visible: AtomicBool,
    interactive: AtomicBool,
    selftest: Mutex<SelfTest>,
    /// Last style applied (opacity is restored from it after the probe).
    style: Mutex<Overlay>,
}

#[derive(Serialize)]
pub struct OverlayView {
    pub visible: bool,
    pub live: bool,
    pub selftest: SelfTest,
}

impl OverlayCtl {
    pub fn new(display: Arc<DisplayState>, style: Overlay) -> Self {
        Self {
            display,
            visible: AtomicBool::new(false),
            interactive: AtomicBool::new(false),
            selftest: Mutex::new(SelfTest::Pending),
            style: Mutex::new(style),
        }
    }

    pub fn is_interactive(&self) -> bool {
        self.interactive.load(Ordering::SeqCst)
    }

    pub fn view(&self) -> OverlayView {
        OverlayView {
            visible: self.visible.load(Ordering::SeqCst),
            live: self.display.overlay_live(),
            selftest: self.selftest.lock().unwrap().clone(),
        }
    }

    /// Live = on screen and proven hidden from capture.
    fn update_live(&self) {
        let live = self.visible.load(Ordering::SeqCst) && *self.selftest.lock().unwrap() == SelfTest::Hidden;
        self.display.set_overlay_live(live);
    }
}

/// What the page shows under the cards when the overlay can't take answers.
fn notice(t: &SelfTest) -> Option<String> {
    match t {
        SelfTest::Pending | SelfTest::Running | SelfTest::Hidden => None,
        SelfTest::Visible => Some(
            "This Mac's screen capture can see the overlay, so a screen share would show it. Answers stay on your phone."
                .into(),
        ),
        SelfTest::Unknown(why) => {
            Some(format!("Couldn't confirm the overlay is hidden from screen sharing ({why}). Answers stay on your phone."))
        }
    }
}

// ---------- macOS window ----------

/// The panel class, in its own module: the macro brings its own imports.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)] // tauri-nspanel's class definition (objc2 `define_class!`).
mod panel_class {
    tauri_nspanel::tauri_panel! {
        panel!(OverlayPanel {
            config: {
                can_become_key_window: false,
                can_become_main_window: false,
                becomes_key_only_if_needed: true,
                is_floating_panel: true
            }
        })
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)] // AppKit event monitors: the handler receives a raw NSEvent pointer.
mod mac {
    use super::panel_class::OverlayPanel;
    use super::*;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{
        NSAccessibility, NSEvent, NSEventMask, NSEventModifierFlags, NSWindowCollectionBehavior, NSWindowStyleMask,
    };
    use std::ptr::NonNull;
    use tauri_nspanel::{ManagerExt, WebviewWindowExt};

    /// `NSStatusWindowLevel`: above normal and floating windows (Zoom's floating controls), below
    /// system alerts.
    const LEVEL_STATUS: i64 = 25;

    pub fn create(app: &AppHandle, style: &Overlay) -> tauri::Result<()> {
        let (x, y) = position_for(app, style);
        // Debug builds only: leave capture protection off to prove the self-test catches it.
        let protect = !(cfg!(debug_assertions) && std::env::var_os("SSC_OVERLAY_UNPROTECTED").is_some());
        let window = tauri::WebviewWindowBuilder::new(app, LABEL, tauri::WebviewUrl::App("overlay.html".into()))
            .title("")
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .resizable(false)
            .skip_taskbar(true)
            .focused(false)
            .visible(false)
            .always_on_top(true)
            .visible_on_all_workspaces(true)
            .accept_first_mouse(true)
            .content_protected(protect)
            .inner_size(style.width as f64, style.height as f64)
            .position(x as f64, y as f64)
            .build()?;
        let panel = window.to_panel::<OverlayPanel>()?;
        panel.set_level(LEVEL_STATUS);
        panel.set_ignores_mouse_events(true);
        panel.set_hides_on_deactivate(false);
        panel.set_has_shadow(false);
        panel.set_opaque(false);
        panel.set_alpha_value(style.opacity);
        panel.set_collection_behavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        // Via the panel, not raw setStyleMask: it also sets WindowServer's activation-prevention
        // tag, without which an ⌥-click on the overlay activates the agent and steals focus from
        // the meeting app (measured). Fail closed: no overlay beats one that steals focus.
        if let Err(e) = panel.set_style_mask(NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel) {
            let _ = window.destroy();
            return Err(tauri::Error::Io(std::io::Error::other(format!(
                "overlay: non-activating style rejected: {e}"
            ))));
        }
        let ns = panel.as_panel();
        // Out of the accessibility tree: screen readers and AX scrapers don't see the panel.
        // The page adds aria-hidden for the web content.
        ns.setAccessibilityElement(false);
        ns.contentView().inspect(|v| v.setAccessibilityElement(false));
        if !protect {
            ssc_core::logbus::warn("ssc-agent", "overlay: capture protection OFF (SSC_OVERLAY_UNPROTECTED, test only)");
        }
        Ok(())
    }

    /// Default or saved top-left, in points.
    pub fn position_for(app: &AppHandle, style: &Overlay) -> (i32, i32) {
        if let Some(p) = style.position {
            let displays: Vec<_> = app
                .available_monitors()
                .unwrap_or_default()
                .iter()
                .map(|m| {
                    let s = m.scale_factor();
                    let (pos, size) = (m.position(), m.size());
                    (pos.x as f64 / s, pos.y as f64 / s, size.width as f64 / s, size.height as f64 / s)
                })
                .collect();
            if on_a_display(p, style.width, &displays) {
                return p;
            }
        }
        match app.primary_monitor() {
            Ok(Some(m)) => {
                let s = m.scale_factor();
                default_position(
                    m.position().x as f64 / s,
                    m.position().y as f64 / s,
                    m.size().width as f64 / s,
                    style.width as f64,
                )
            }
            _ => (200, TOP_GAP_PT as i32),
        }
    }

    pub fn set_visible(app: &AppHandle, show: bool) {
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Ok(p) = app2.get_webview_panel(LABEL) {
                if show { p.show() } else { p.hide() }
            }
        });
    }

    pub fn set_alpha(app: &AppHandle, alpha: f64) {
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Ok(p) = app2.get_webview_panel(LABEL) {
                p.set_alpha_value(alpha);
            }
        });
    }

    thread_local! {
        // Main thread only: the native self-test probe while it is up.
        static PROBE: std::cell::RefCell<Option<Retained<objc2_app_kit::NSBox>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Put up (`on`) or take down the self-test probe: a native magenta square at the panel's
    /// top-left, above the web page, so the test doesn't depend on the page having loaded.
    /// Resolves to whether the window is set to `sharingType == none`; `None` if the panel is
    /// missing.
    pub fn probe(app: &AppHandle, on: bool) -> tokio::sync::oneshot::Receiver<Option<bool>> {
        use objc2_app_kit::{NSBox, NSBoxType, NSColor, NSTitlePosition, NSWindowSharingType};
        use objc2_foundation::{NSPoint, NSRect, NSSize};
        let (tx, rx) = tokio::sync::oneshot::channel();
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || {
            let Ok(p) = app2.get_webview_panel(LABEL) else {
                let _ = tx.send(None);
                return;
            };
            let ns = p.as_panel();
            let protected = ns.sharingType() == NSWindowSharingType::None;
            PROBE.with(|slot| {
                if let Some(v) = slot.borrow_mut().take() {
                    v.removeFromSuperview();
                }
                let (Some(cv), Some(mtm)) = (ns.contentView(), objc2::MainThreadMarker::new()) else {
                    return;
                };
                if on {
                    let side = PROBE_PT as f64;
                    let y = if cv.isFlipped() { 0.0 } else { cv.frame().size.height - side };
                    let b = NSBox::initWithFrame(
                        mtm.alloc::<NSBox>(),
                        NSRect::new(NSPoint::new(0.0, y), NSSize::new(side, side)),
                    );
                    b.setBoxType(NSBoxType::Custom);
                    b.setTitlePosition(NSTitlePosition::NoTitle);
                    b.setBorderWidth(0.0);
                    b.setFillColor(&NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 0.0, 1.0, 1.0));
                    cv.addSubview(&b);
                    *slot.borrow_mut() = Some(b);
                }
                ns.display();
            });
            let _ = tx.send(Some(protected));
        });
        rx
    }

    pub fn set_interactive(app: &AppHandle, on: bool) {
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Ok(p) = app2.get_webview_panel(LABEL) {
                p.set_ignores_mouse_events(!on);
            }
        });
    }

    /// ⌥ alone held → interactive. A global monitor (events going to other apps; needs the
    /// Accessibility permission the agent already has) plus a local one (our own windows).
    /// Called once, on the main thread, from `setup`.
    pub fn install_option_monitor(app: &AppHandle) {
        let on_flags = {
            let app = app.clone();
            move |flags: NSEventModifierFlags| {
                let on = option_alone(
                    flags.contains(NSEventModifierFlags::Option),
                    flags.contains(NSEventModifierFlags::Shift),
                    flags.contains(NSEventModifierFlags::Control),
                    flags.contains(NSEventModifierFlags::Command),
                );
                super::on_option(&app, on);
            }
        };
        let f1 = on_flags.clone();
        let global = block2::RcBlock::new(move |ev: NonNull<NSEvent>| {
            // SAFETY: AppKit hands the handler a valid event for the duration of the call.
            f1(unsafe { ev.as_ref() }.modifierFlags());
        });
        let local = block2::RcBlock::new(move |ev: NonNull<NSEvent>| -> *mut NSEvent {
            // SAFETY: as above; returning the event passes it on unchanged.
            on_flags(unsafe { ev.as_ref() }.modifierFlags());
            ev.as_ptr()
        });
        // SAFETY: the handlers are 'static blocks; the monitors live for the whole process.
        let tokens: [Option<Retained<AnyObject>>; 2] = unsafe {
            [
                NSEvent::addGlobalMonitorForEventsMatchingMask_handler(NSEventMask::FlagsChanged, &global),
                NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::FlagsChanged, &local),
            ]
        };
        if tokens.iter().any(Option::is_none) {
            ssc_core::logbus::warn("ssc-agent", "overlay: ⌥ monitor not installed; the overlay stays click-through");
        }
        // Process-lifetime monitors: never removed.
        std::mem::forget(tokens);
    }
}

#[cfg(target_os = "macos")]
pub use mac::{create, install_option_monitor};

#[cfg(not(target_os = "macos"))]
pub fn create(_app: &AppHandle, _style: &Overlay) -> tauri::Result<()> {
    Ok(())
}
#[cfg(not(target_os = "macos"))]
pub fn install_option_monitor(_app: &AppHandle) {}

fn emit<T: Serialize + Clone>(app: &AppHandle, event: &str, payload: T) {
    let _ = app.emit_to(LABEL, event, payload);
}

fn on_option(app: &AppHandle, on: bool) {
    let ctl = app.state::<OverlayCtl>();
    if !ctl.visible.load(Ordering::SeqCst) || ctl.interactive.swap(on, Ordering::SeqCst) == on {
        return;
    }
    #[cfg(target_os = "macos")]
    mac::set_interactive(app, on);
    emit(app, "overlay:interact", on);
}

#[derive(Clone, Serialize)]
struct StyleEvent {
    font_size: u32,
    notice: Option<String>,
}

/// Opacity, size, position and text size, applied live.
pub fn apply_style(app: &AppHandle, style: &Overlay) {
    let ctl = app.state::<OverlayCtl>();
    *ctl.style.lock().unwrap() = style.clone();
    if let Some(w) = app.get_webview_window(LABEL) {
        let _ = w.set_size(tauri::LogicalSize::new(style.width as f64, style.height as f64));
        #[cfg(target_os = "macos")]
        {
            let (x, y) = mac::position_for(app, style);
            let _ = w.set_position(tauri::LogicalPosition::new(x as f64, y as f64));
        }
    }
    if *ctl.selftest.lock().unwrap() != SelfTest::Running {
        #[cfg(target_os = "macos")]
        mac::set_alpha(app, style.opacity);
    }
    let notice = notice(&ctl.selftest.lock().unwrap());
    emit(app, "overlay:style", StyleEvent { font_size: style.font_size, notice });
}

/// Show or hide. The first show runs the capture self-test.
pub fn set_visible(app: &AppHandle, show: bool) {
    let ctl = app.state::<OverlayCtl>();
    ctl.visible.store(show, Ordering::SeqCst);
    if !show {
        ctl.interactive.store(false, Ordering::SeqCst);
        #[cfg(target_os = "macos")]
        mac::set_interactive(app, false);
    }
    #[cfg(target_os = "macos")]
    mac::set_visible(app, show);
    ctl.update_live();
    let first = show && {
        let mut t = ctl.selftest.lock().unwrap();
        let first = *t == SelfTest::Pending;
        if first {
            *t = SelfTest::Running;
        }
        first
    };
    if first {
        let app = app.clone();
        tauri::async_runtime::spawn(async move { run_selftest(&app).await });
    }
    ssc_core::logbus::info("ssc-agent", if show { "overlay shown" } else { "overlay hidden" });
}

pub fn toggle(app: &AppHandle) -> bool {
    let show = !app.state::<OverlayCtl>().visible.load(Ordering::SeqCst);
    set_visible(app, show);
    show
}

/// Draw the probe, capture its spot through ScreenCaptureKit, decide.
async fn run_selftest(app: &AppHandle) {
    let ctl = app.state::<OverlayCtl>();
    let opacity = ctl.style.lock().unwrap().opacity;
    #[cfg(target_os = "macos")]
    mac::set_alpha(app, 1.0);
    #[cfg(target_os = "macos")]
    let protected = mac::probe(app, true).await.ok().flatten();
    #[cfg(not(target_os = "macos"))]
    let protected: Option<bool> = None;
    // Let the window server composite the probe.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let result = probe_capture(app).await;
    #[cfg(target_os = "macos")]
    let _ = mac::probe(app, false).await;
    #[cfg(target_os = "macos")]
    mac::set_alpha(app, opacity);
    let t = judge(result, protected);
    ssc_core::logbus::emit(
        if t == SelfTest::Hidden { ssc_core::protocol::LogLevel::Info } else { ssc_core::protocol::LogLevel::Warn },
        "ssc-agent",
        format!("overlay capture self-test: {t:?}"),
    );
    *ctl.selftest.lock().unwrap() = t.clone();
    ctl.update_live();
    let style = ctl.style.lock().unwrap().clone();
    emit(app, "overlay:style", StyleEvent { font_size: style.font_size, notice: notice(&t) });
}

#[cfg(target_os = "macos")]
async fn probe_capture(app: &AppHandle) -> Result<f64, String> {
    use ssc_screen::ocr::ColorSource;
    let w = app.get_webview_window(LABEL).ok_or("no overlay window")?;
    let scale = w.scale_factor().map_err(|e| e.to_string())?;
    let pos = w.inner_position().map_err(|e| e.to_string())?.to_logical::<f64>(scale);
    // Inset by 4 pt so edge blending can't dilute the result.
    let rect = ssc_core::types::Rect {
        x: pos.x.round() as i32 + 4,
        y: pos.y.round() as i32 + 4,
        w: PROBE_PT - 8,
        h: PROBE_PT - 8,
    };
    let frame = tauri::async_runtime::spawn_blocking(move || ssc_screen::macos::SckCapture.capture_color(rect, 64))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    Ok(magenta_fraction(&frame.rgb))
}

#[cfg(not(target_os = "macos"))]
async fn probe_capture(_app: &AppHandle) -> Result<f64, String> {
    Err("the capture self-test is macOS only".into())
}

/// Forward a system's overlay feed into the overlay window until that system shuts down.
pub fn spawn_forwarder(app: &AppHandle, mut rx: tokio::sync::broadcast::Receiver<ssc_core::protocol::Message>) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            match rx.recv().await {
                Ok(m) => emit(&app, "overlay:msg", m),
                Err(RecvError::Lagged(n)) => {
                    ssc_core::logbus::warn("ssc-agent", format!("overlay fell behind, {n} frames skipped"))
                }
                Err(RecvError::Closed) => break,
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_position_must_be_on_a_display() {
        let laptop = (0.0, 0.0, 1512.0, 982.0);
        let external = (1512.0, 0.0, 2560.0, 1440.0);
        assert!(on_a_display((536, 44), 440, &[laptop]));
        assert!(on_a_display((2000, 100), 440, &[laptop, external]));
        // Saved on the external monitor, which is now unplugged.
        assert!(!on_a_display((2000, 100), 440, &[laptop]));
        // Top bar dragged above the screen, or no display info at all.
        assert!(!on_a_display((536, -40), 440, &[laptop]));
        assert!(!on_a_display((536, 44), 440, &[]));
    }

    #[test]
    fn hidden_needs_both_proofs() {
        assert_eq!(judge(Ok(0.0), Some(true)), SelfTest::Hidden);
        assert!(matches!(judge(Ok(0.0), Some(false)), SelfTest::Unknown(_)));
        assert!(matches!(judge(Ok(0.0), None), SelfTest::Unknown(_)));
        // Seen on screen is Visible whatever the setting claims.
        assert_eq!(judge(Ok(1.0), Some(true)), SelfTest::Visible);
        assert_eq!(judge(Ok(1.0), Some(false)), SelfTest::Visible);
        assert!(matches!(judge(Err("x".into()), Some(true)), SelfTest::Unknown(_)));
    }

    #[test]
    fn verdict_thresholds() {
        assert_eq!(verdict(0.0), SelfTest::Hidden);
        assert_eq!(verdict(0.05), SelfTest::Hidden);
        assert_eq!(verdict(0.5), SelfTest::Visible);
        assert_eq!(verdict(1.0), SelfTest::Visible);
        assert!(matches!(verdict(0.3), SelfTest::Unknown(_)));
    }

    #[test]
    fn magenta_counting() {
        let magenta = [255u8, 0, 255];
        let white = [255u8, 255, 255];
        let img: Vec<u8> = [magenta, magenta, magenta, white].concat();
        assert!((magenta_fraction(&img) - 0.75).abs() < 1e-9);
        assert_eq!(magenta_fraction(&[]), 0.0);
        // Pink and purple are not the probe.
        assert_eq!(magenta_fraction(&[255, 120, 255, 128, 0, 128]), 0.0);
    }

    #[test]
    fn default_spot_is_top_centre() {
        assert_eq!(default_position(0.0, 0.0, 1512.0, 440.0), (536, 44));
        // A second display to the left, and a panel wider than the display.
        assert_eq!(default_position(-1920.0, 0.0, 1920.0, 440.0), (-1180, 44));
        assert_eq!(default_position(0.0, 0.0, 300.0, 440.0), (0, 44));
    }

    #[test]
    fn only_bare_option_makes_it_interactive() {
        assert!(option_alone(true, false, false, false));
        assert!(!option_alone(true, true, false, false)); // ⌥⇧O hotkey
        assert!(!option_alone(true, false, false, true));
        assert!(!option_alone(false, false, false, false));
    }

    #[test]
    fn notice_only_when_not_hidden() {
        assert!(notice(&SelfTest::Hidden).is_none());
        assert!(notice(&SelfTest::Pending).is_none());
        assert!(notice(&SelfTest::Visible).unwrap().contains("phone"));
        assert!(notice(&SelfTest::Unknown("x".into())).unwrap().contains("(x)"));
    }
}
