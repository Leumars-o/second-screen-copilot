//! CR-26/CR-27: the on-screen overlay, a compact control panel and answer view besides the phone.
//!
//! The window is an `NSPanel` (via `tauri-nspanel`) that:
//! - never activates the app (non-activating panel, shown with `orderFrontRegardless`), so the
//!   app being used (Zoom, a browser) stays frontmost;
//! - takes the mouse while the pointer is over it (buttons, scrolling, dragging by its top bar)
//!   without moving keyboard focus: it cannot become key, so the app underneath keeps focus and
//!   its page sees no blur (measured: button clicks leave the other window key);
//! - takes the keyboard only while its text box is in use ([`set_keyboard`]): clicking into the
//!   box makes it key (that one is visible to the app below as a blur), and Enter, Esc or
//!   leaving the box hands focus straight back (measured: the other window becomes key again);
//! - floats at status-bar level on every Space, including over full-screen apps, and stays out
//!   of ⌘Tab, ⌘\` and Mission Control;
//! - is excluded from screen capture (`sharingType = .none`) and from the accessibility tree.
//!
//! Exclusion from capture is not taken on trust: the first time the overlay is shown, it draws a
//! marker and the agent captures that spot through ScreenCaptureKit ([`magenta_fraction`]). Only
//! when the marker is absent from the capture is the overlay "live" and gets answers
//! ([`ssc_pipeline::display`]); otherwise answers stay on the phone and the overlay says why.

use serde::{Deserialize, Serialize};
use ssc_core::config::Overlay;
use ssc_core::protocol::Command;
use ssc_pipeline::display::DisplayState;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};

pub const LABEL: &str = "overlay";
/// The native probe square drawn at the panel's top-left during the self-test, in points.
pub const PROBE_PT: i32 = 24;
/// Default gap below the top of the main display (clears the menu bar and notch).
const TOP_GAP_PT: f64 = 44.0;
/// Height of the collapsed overlay: the top bar only.
pub const BAR_PT: u32 = 40;

/// May the panel become key (take the keyboard)? Only while its text box is in use. Read by
/// AppKit on every `canBecomeKeyWindow`, so a WebView asking for key on an ordinary click is
/// refused unless the user is typing.
static KEYBOARD: AtomicBool = AtomicBool::new(false);

pub fn keyboard_allowed() -> bool {
    KEYBOARD.load(Ordering::SeqCst)
}

/// What the overlay page may ask for (`overlay_action`). Anything else is rejected at
/// deserialisation.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    /// A phone command, run through the same handler (only those [`allowed`] lets through).
    Command {
        command: Command,
    },
    /// Start capture with a profile, or stop it.
    Listen {
        profile: Option<String>,
    },
    AnswerNow,
    /// The text box got (`on`) or lost the user's typing.
    Keyboard {
        on: bool,
    },
    Size {
        size: SizePreset,
    },
    Opacity {
        opacity: f64,
    },
    /// Show the user's own lines in the transcript.
    ShowMine {
        on: bool,
    },
    Collapse {
        on: bool,
    },
    Hide,
    /// The overlay's controls state ([`Snapshot`]).
    Sync,
    /// CR-28: the teleprompter library ([`Reply::Scripts`]). Read-only.
    Scripts,
    /// CR-28: one script's text ([`Reply::Script`]). Read-only; only while the overlay is live
    /// (proven hidden from capture), like answers.
    Script {
        id: String,
    },
    /// CR-28: the prompter came on screen (`on`) or left it: its arrow hotkeys follow.
    Prompter {
        on: bool,
    },
    /// CR-30: start voice-follow on a script with an engine, or stop it.
    Follow {
        on: bool,
        engine: Option<ssc_pipeline::follow::session::Engine>,
        script: Option<String>,
    },
    /// CR-30: the user moved the text; voice-follow carries on from this word.
    FollowSeek {
        token: u32,
    },
}

/// What `overlay_action` returns. Untagged: the page tells them apart by the action it sent.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum Reply {
    Snapshot(Box<Snapshot>),
    Scripts { scripts: Vec<ScriptRef> },
    Script(ScriptText),
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ScriptRef {
    pub id: String,
    pub title: String,
    pub words: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ScriptText {
    pub id: String,
    pub title: String,
    pub body: String,
    /// CR-29: the document's styling (validated when read from the database).
    pub rich: Option<ssc_memory::rich::RichDoc>,
    /// Style indices read aloud; the page dims the others.
    pub spoken: Vec<u16>,
    /// CR-30: the read-aloud words on screen ([block, run, utf16 start, end]); voice-follow
    /// reports places as indices into this list.
    pub tokens: Vec<[u32; 4]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SizePreset {
    S,
    M,
    L,
    Xl,
}

/// Width × height in points for a size preset.
pub fn preset(size: SizePreset) -> (u32, u32) {
    match size {
        SizePreset::S => (360, 240),
        SizePreset::M => (440, 340),
        SizePreset::L => (560, 440),
        SizePreset::Xl => (720, 560),
    }
}

/// Phone commands the overlay may send. Reading, answering, the screen stack and switching
/// instructions on or off; never deleting or editing memory, instructions or contacts (those
/// stay on the phone and in settings, so a bug in the overlay page can't destroy anything).
pub fn allowed(c: &Command) -> bool {
    use Command::*;
    match c {
        Pin { .. }
        | Regenerate { .. }
        | Shorter { .. }
        | Number { .. }
        | ExpandAll { .. }
        | Screen
        | AgentSync
        | Followup { .. }
        | Feedback { .. }
        | InstructionList
        | InstructionScreen
        | InstructionSetActive { .. }
        | StackList
        | StackAdd
        | StackRemove { .. }
        | StackClear
        | StackSend { .. } => true,
        MemoryList { .. }
        | MemoryUpdate { .. }
        | MemoryDelete { .. }
        | ContactConfirm { .. }
        | InstructionAdd { .. }
        | InstructionUpdate { .. }
        | InstructionDelete { .. } => false,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileRef {
    pub id: String,
    pub name: String,
}

/// What the overlay's controls show.
#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub running: bool,
    pub capturing: bool,
    pub profiles: Vec<ProfileRef>,
    pub answers_to: ssc_core::config::DisplayTarget,
    pub live: bool,
    pub opacity: f64,
    pub font_size: u32,
    pub size: Option<SizePreset>,
    pub collapsed: bool,
    pub show_my_transcript: bool,
    pub notice: Option<String>,
    /// CR-30: voice-follow engines usable now.
    pub follow_engines: ssc_pipeline::follow::session::Engines,
}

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

/// Overlay runtime state, managed by Tauri.
pub struct OverlayCtl {
    pub display: Arc<DisplayState>,
    visible: AtomicBool,
    collapsed: AtomicBool,
    /// CR-28: the prompter view is on screen in the overlay (its arrow hotkeys are wanted).
    prompter: AtomicBool,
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
            collapsed: AtomicBool::new(false),
            prompter: AtomicBool::new(false),
            selftest: Mutex::new(SelfTest::Pending),
            style: Mutex::new(style),
        }
    }

    pub fn is_collapsed(&self) -> bool {
        self.collapsed.load(Ordering::SeqCst)
    }

    pub fn set_collapsed(&self, on: bool) {
        self.collapsed.store(on, Ordering::SeqCst);
    }

    pub fn set_prompter(&self, on: bool) {
        self.prompter.store(on, Ordering::SeqCst);
    }

    /// The prompter's arrow hotkeys apply: it is the open view of a visible, expanded overlay.
    pub fn prompter_keys_wanted(&self) -> bool {
        self.prompter.load(Ordering::SeqCst) && self.visible.load(Ordering::SeqCst) && !self.is_collapsed()
    }

    pub fn is_visible(&self) -> bool {
        self.visible.load(Ordering::SeqCst)
    }

    /// CR-30: the prompter is the view on screen (voice-follow may keep the mic on).
    pub fn prompter_on_screen(&self) -> bool {
        self.prompter.load(Ordering::SeqCst) && self.visible.load(Ordering::SeqCst)
    }

    pub fn style(&self) -> Overlay {
        self.style.lock().unwrap().clone()
    }

    pub fn notice(&self) -> Option<String> {
        notice(&self.selftest.lock().unwrap())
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
                can_become_key_window: super::keyboard_allowed(),
                can_become_main_window: false,
                becomes_key_only_if_needed: true,
                is_floating_panel: true
            }
        })
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)] // objc2 AppKit calls.
mod mac {
    use super::panel_class::OverlayPanel;
    use super::*;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSAccessibility, NSWindowCollectionBehavior, NSWindowStyleMask};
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
        // tag, without which a click on the overlay activates the agent and steals focus from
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

    /// Let the panel take the keyboard (`on`: the user clicked into its text box) or hand it
    /// back. Handing back = order out and in again, which returns key status to the window of
    /// the app underneath (measured on macOS 26.2; `resignKeyWindow` alone doesn't).
    pub fn set_keyboard(app: &AppHandle, on: bool) {
        KEYBOARD.store(on, Ordering::SeqCst);
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || {
            let Ok(p) = app2.get_webview_panel(LABEL) else { return };
            let ns = p.as_panel();
            if on {
                ns.makeKeyWindow();
            } else if ns.isKeyWindow() {
                ns.orderOut(None);
                ns.orderFrontRegardless();
            }
        });
    }
}

#[cfg(target_os = "macos")]
pub use mac::{create, set_keyboard};

#[cfg(not(target_os = "macos"))]
pub fn create(_app: &AppHandle, _style: &Overlay) -> tauri::Result<()> {
    Ok(())
}
#[cfg(not(target_os = "macos"))]
pub fn set_keyboard(_app: &AppHandle, on: bool) {
    KEYBOARD.store(on, Ordering::SeqCst);
}

fn emit<T: Serialize + Clone>(app: &AppHandle, event: &str, payload: T) {
    let _ = app.emit_to(LABEL, event, payload);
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
        let h = if ctl.is_collapsed() { BAR_PT } else { style.height };
        let _ = w.set_size(tauri::LogicalSize::new(style.width as f64, h as f64));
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
        set_keyboard(app, false);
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
    fn overlay_commands_never_destroy() {
        use uuid::Uuid;
        let id = Uuid::nil();
        assert!(allowed(&Command::Regenerate { answer_id: id }));
        assert!(allowed(&Command::Followup { answer_id: None, text: "why".into() }));
        assert!(allowed(&Command::StackSend { text: None }));
        assert!(allowed(&Command::InstructionSetActive { id, active: false }));
        assert!(!allowed(&Command::MemoryDelete { id }));
        assert!(!allowed(&Command::InstructionDelete { id }));
        assert!(!allowed(&Command::InstructionAdd { title: None, text: "x".into() }));
        assert!(!allowed(&Command::ContactConfirm { suggestion_id: id, accept: true }));
    }

    #[test]
    fn actions_parse_strictly() {
        let a: Action = serde_json::from_str(
            r#"{"kind":"command","command":{"action":"shorter","answer_id":"00000000-0000-0000-0000-000000000000"}}"#,
        )
        .expect("command action");
        assert!(matches!(a, Action::Command { command: Command::Shorter { .. } }));
        let a: Action = serde_json::from_str(r#"{"kind":"size","size":"xl"}"#).unwrap();
        assert!(matches!(a, Action::Size { size: SizePreset::Xl }));
        assert!(serde_json::from_str::<Action>(r#"{"kind":"set_secret","key":"x"}"#).is_err());
        assert!(serde_json::from_str::<Action>(r#"{"kind":"keyboard","on":true,"extra":1}"#).is_err());
        let a: Action = serde_json::from_str(r#"{"kind":"script","id":"abc"}"#).unwrap();
        assert!(matches!(a, Action::Script { id } if id == "abc"));
        // Scripts are read-only from the overlay: no edit or delete kinds exist.
        for kind in ["script_add", "script_update", "script_delete", "import_script_media"] {
            assert!(serde_json::from_str::<Action>(&format!(r#"{{"kind":"{kind}","id":"x"}}"#)).is_err(), "{kind}");
        }
    }

    #[test]
    fn replies_serialize_flat() {
        let r = Reply::Scripts { scripts: vec![ScriptRef { id: "a".into(), title: "T".into(), words: 3 }] };
        assert_eq!(serde_json::to_string(&r).unwrap(), r#"{"scripts":[{"id":"a","title":"T","words":3}]}"#);
        let r = Reply::Script(ScriptText {
            id: "a".into(),
            title: "T".into(),
            body: "b".into(),
            rich: None,
            spoken: vec![],
            tokens: vec![[0, 0, 0, 1]],
        });
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"id":"a","title":"T","body":"b","rich":null,"spoken":[],"tokens":[[0,0,0,1]]}"#
        );
        let a: Action = serde_json::from_str(r#"{"kind":"follow","on":true,"engine":"whisper","script":"x"}"#).unwrap();
        assert!(matches!(
            a,
            Action::Follow { on: true, engine: Some(ssc_pipeline::follow::session::Engine::Whisper), .. }
        ));
        assert!(serde_json::from_str::<Action>(r#"{"kind":"follow","on":true,"engine":"openai"}"#).is_err());
    }

    #[test]
    fn prompter_keys_only_while_it_is_on_screen() {
        let ctl = OverlayCtl::new(
            Arc::new(DisplayState::new(ssc_core::config::DisplayTarget::default())),
            Overlay::default(),
        );
        ctl.set_prompter(true);
        assert!(!ctl.prompter_keys_wanted(), "overlay hidden");
        ctl.visible.store(true, Ordering::SeqCst);
        assert!(ctl.prompter_keys_wanted());
        ctl.set_collapsed(true);
        assert!(!ctl.prompter_keys_wanted(), "collapsed to its bar");
        ctl.set_collapsed(false);
        ctl.set_prompter(false);
        assert!(!ctl.prompter_keys_wanted(), "another view open");
    }

    #[test]
    fn presets_fit_the_config_limits() {
        for p in [SizePreset::S, SizePreset::M, SizePreset::L, SizePreset::Xl] {
            let (w, h) = preset(p);
            let o = Overlay { width: w, height: h, ..Overlay::default() }.clamped();
            assert_eq!((o.width, o.height), (w, h), "{p:?}");
        }
    }

    #[test]
    fn notice_only_when_not_hidden() {
        assert!(notice(&SelfTest::Hidden).is_none());
        assert!(notice(&SelfTest::Pending).is_none());
        assert!(notice(&SelfTest::Visible).unwrap().contains("phone"));
        assert!(notice(&SelfTest::Unknown("x".into())).unwrap().contains("(x)"));
    }
}
