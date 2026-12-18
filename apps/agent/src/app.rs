//! Tauri shell: tray icon, global hotkeys, settings window and the commands the page calls.
//! All logic lives in `ssc-pipeline` (and `settings.rs` for UI rules); this file is glue.

use crate::slot::Slot;
use crate::{overlay, permissions, settings};
use serde::Serialize;
use ssc_core::config::{Config, Overlay, data_dir};
use ssc_core::protocol::SessionEndReason;
use ssc_core::secrets::{KeychainStore, Secret, SecretStore};
use ssc_core::types::{AboutMe, Profile};
use ssc_pipeline::display::DisplayState;
use ssc_pipeline::system::{self, System};
use ssc_pipeline::transport::{revoke_device, store_device};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

const TRAY_ID: &str = "ssc";

pub struct AppState {
    cfg: Mutex<Config>,
    /// H3: readers clone the `Arc` out; nothing holds a lock across an await on the system.
    system: Slot<System>,
    secrets: Arc<dyn SecretStore>,
    tray_visible: AtomicBool,
    last_error: Mutex<Option<String>>,
    /// Model download progress for the settings page ("whisper: 40%"), None when idle.
    download: Arc<Mutex<Option<String>>>,
    downloading: AtomicBool,
    handle: std::sync::OnceLock<AppHandle>,
    /// CR-26: phone / overlay routing, kept across system restarts.
    display: Arc<DisplayState>,
}

type Res<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl AppState {
    async fn start_system(&self) {
        let _l = self.system.lifecycle().await;
        self.start_locked().await;
    }

    async fn stop_system(&self) {
        let _l = self.system.lifecycle().await;
        self.stop_locked().await;
    }

    async fn restart(&self) {
        let _l = self.system.lifecycle().await;
        self.stop_locked().await;
        self.start_locked().await;
    }

    /// Caller holds the lifecycle lock.
    async fn start_locked(&self) {
        let cfg = self.cfg.lock().unwrap().clone();
        let dl = self.download.clone();
        let progress = move |p: ssc_memory::download::Progress<'_>| {
            *dl.lock().unwrap() = Some(progress_text("embedder", &p));
        };
        let r = system::build(cfg.clone(), self.secrets.clone(), &progress, self.display.clone()).await;
        *self.download.lock().unwrap() = None;
        match r {
            Ok(s) => {
                *self.last_error.lock().unwrap() = None;
                let need_whisper = system::needs_whisper_download(&s);
                let s = Arc::new(s);
                if let Some(app) = self.handle.get() {
                    overlay::spawn_forwarder(app, s.display.subscribe());
                    // A new system (start or restart): the overlay re-reads its controls state.
                    let _ = tauri::Emitter::emit_to(app, overlay::LABEL, "overlay:sync", ());
                }
                // CR-23: agent.status for the phone. Weak: the pipeline lives inside the system.
                let weak = Arc::downgrade(&s);
                let lan: crate::health::LanStatusFn =
                    Arc::new(move || weak.upgrade().map_or(ssc_transport::LanTlsStatus::Off, |s| s.lan_tls.status()));
                s.pipeline.set_status_provider(crate::health::provider(cfg.clone(), self.secrets.clone(), lan));
                ssc_core::logbus::info("ssc-agent", format!("agent started ({:?} mode)", cfg.mode));
                if let Some(old) = self.system.replace(Some(s)) {
                    shutdown(&self.secrets, old).await;
                }
                if need_whisper {
                    self.spawn_whisper_download();
                }
            }
            Err(e) => {
                ssc_core::logbus::error("ssc-agent", format!("agent failed to start: {e}"));
                *self.last_error.lock().unwrap() = Some(e.to_string());
                if let Some(old) = self.system.take() {
                    shutdown(&self.secrets, old).await;
                }
            }
        }
    }

    /// Caller holds the lifecycle lock. The slot is emptied first, so readers see "not running"
    /// at once instead of waiting for the shutdown (H3).
    async fn stop_locked(&self) {
        let taken = self.system.take();
        if let Some(s) = taken {
            shutdown(&self.secrets, s).await;
        }
    }

    /// Fetch the whisper model in the background, then restart so STT picks it up.
    fn spawn_whisper_download(&self) {
        let Some(app) = self.handle.get().cloned() else { return };
        if self.downloading.swap(true, Ordering::SeqCst) {
            return;
        }
        tauri::async_runtime::spawn(async move {
            let st = app.state::<AppState>();
            let dl = st.download.clone();
            let progress = move |p: ssc_memory::download::Progress<'_>| {
                *dl.lock().unwrap() = Some(progress_text("whisper", &p));
            };
            let r = system::download_whisper(&progress).await;
            st.downloading.store(false, Ordering::SeqCst);
            match r {
                Ok(_) => {
                    *st.download.lock().unwrap() = None;
                    // Don't cut a running call short; the next restart picks the model up.
                    let capturing = st.system.get().is_some_and(|s| s.pipeline.is_capturing());
                    if !capturing {
                        st.restart().await;
                    }
                }
                Err(e) => *st.download.lock().unwrap() = Some(format!("whisper download failed: {e}")),
            }
        });
    }
}

async fn shutdown(secrets: &Arc<dyn SecretStore>, s: Arc<System>) {
    s.pipeline.shutdown().await;
    if let Some(dev) = s.transport.device_snapshot().await {
        let _ = store_device(&**secrets, &data_dir(), &dev);
    }
    s.transport.shutdown();
    s.background.cancel();
}

fn progress_text(what: &str, p: &ssc_memory::download::Progress<'_>) -> String {
    if p.total > 0 {
        format!("Downloading {what} model ({}): {}%", p.file, p.done * 100 / p.total)
    } else {
        format!("Downloading {what} model ({})…", p.file)
    }
}

// ---------- commands ----------

#[derive(Serialize)]
struct KeyView {
    name: &'static str,
    label: &'static str,
    set: bool,
}

#[derive(Serialize)]
struct StateView {
    config: Config,
    running: bool,
    error: Option<String>,
    capturing: bool,
    session_id: Option<String>,
    stt: String,
    screen_available: bool,
    keys: Vec<KeyView>,
    phone: Option<String>,
    link: Option<String>,
    debug_build: bool,
    tray_visible: bool,
    version: String,
    /// LAN TLS (CR-4) status from `LanTlsManager`.
    lan_tls: Option<ssc_transport::LanTlsStatus>,
    download: Option<String>,
    /// CR-26: overlay on screen, taking answers, and its capture self-test.
    overlay: overlay::OverlayView,
}

#[tauri::command]
async fn get_state(app: AppHandle, st: State<'_, AppState>) -> Res<StateView> {
    let config = st.cfg.lock().unwrap().clone();
    let sys = st.system.get();
    let keys = settings::UI_SECRETS
        .iter()
        .map(|(name, label)| KeyView {
            name,
            label,
            set: settings::secret_key(name)
                .and_then(|k| st.secrets.get(&k).ok().flatten())
                .is_some_and(|s| !s.expose().is_empty()),
        })
        .collect();
    let (phone, link) = match sys.as_ref() {
        Some(s) => {
            let status = s.transport.status();
            let phone = s.transport.device_snapshot().await.map(|d| d.device_name);
            let link = Some(format!(
                "{} · {}{}",
                match status.path {
                    Some(p) => format!("{p:?}"),
                    None => "no link".into(),
                },
                if status.phone_live { "phone online" } else { "phone offline" },
                status.rtt_ms.map(|r| format!(" · RTT {r} ms")).unwrap_or_default()
            ));
            (phone, link)
        }
        None => (None, None),
    };
    Ok(StateView {
        running: sys.is_some(),
        error: st.last_error.lock().unwrap().clone(),
        capturing: sys.as_ref().is_some_and(|s| s.pipeline.is_capturing()),
        session_id: sys.as_ref().and_then(|s| s.pipeline.session_id()).map(|u| u.to_string()),
        stt: sys.as_ref().map(|s| format!("{:?}", s.stt)).unwrap_or_default(),
        screen_available: sys.as_ref().is_some_and(|s| s.screen_available),
        config,
        keys,
        phone,
        link,
        debug_build: settings::TESTING_ALLOWED,
        tray_visible: st.tray_visible.load(Ordering::SeqCst),
        version: crate::cli::version(),
        lan_tls: sys.as_ref().map(|s| s.lan_tls.status()),
        download: st.download.lock().unwrap().clone(),
        overlay: app.state::<overlay::OverlayCtl>().view(),
    })
}

#[tauri::command]
async fn save_config(app: AppHandle, st: State<'_, AppState>, config: Config) -> Res<()> {
    let c = settings::sanitize(config)?;
    c.save(&Config::default_path()).map_err(err)?;
    apply_overlay(&app, &c.overlay);
    *st.cfg.lock().unwrap() = c;
    st.restart().await;
    Ok(())
}

// ---------- CR-26: overlay ----------

fn apply_overlay(app: &AppHandle, o: &Overlay) {
    app.state::<AppState>().display.set_target(o.answers_to);
    overlay::apply_style(app, o);
}

/// Display target and overlay look, applied live: no agent restart, so a call keeps going.
#[tauri::command]
async fn set_overlay(app: AppHandle, st: State<'_, AppState>, overlay: Overlay) -> Res<()> {
    let o = overlay.clamped();
    let c = {
        let mut cfg = st.cfg.lock().unwrap();
        cfg.overlay = o.clone();
        cfg.clone()
    };
    c.save(&Config::default_path()).map_err(err)?;
    apply_overlay(&app, &o);
    Ok(())
}

#[tauri::command]
async fn toggle_overlay(app: AppHandle) -> Res<bool> {
    Ok(overlay::toggle(&app))
}

/// CR-27: the overlay page's only command. Callable from the overlay window only (its
/// capability grants nothing else, and the label is checked here too). Phone commands go through
/// the allowlist in [`overlay::allowed`] and then the same handler as the phone's.
#[tauri::command]
async fn overlay_action(
    app: AppHandle,
    window: tauri::Window,
    action: overlay::Action,
) -> Res<Option<overlay::Snapshot>> {
    use overlay::Action as A;
    if window.label() != overlay::LABEL {
        return Err("overlay window only".into());
    }
    let st = app.state::<AppState>();
    match action {
        A::Command { command } => {
            if !overlay::allowed(&command) {
                return Err("not available from the overlay".into());
            }
            let s = st.system.get().ok_or("agent not running")?;
            s.display.inject(command).map_err(err)?;
            Ok(None)
        }
        A::Listen { profile } => {
            // Starts capture (with the profile, if one is picked) or stops it.
            toggle_capture_inner(&app, profile.filter(|p| !p.is_empty())).await?;
            Ok(Some(overlay_snapshot(&app).await))
        }
        A::AnswerNow => {
            st.system.get().and_then(|s| s.pipeline.answer_now());
            Ok(None)
        }
        A::Keyboard { on } => {
            overlay::set_keyboard(&app, on);
            Ok(None)
        }
        A::Size { size } => {
            let (w, h) = overlay::preset(size);
            update_overlay_style(&app, |o| {
                o.width = w;
                o.height = h;
            })?;
            Ok(Some(overlay_snapshot(&app).await))
        }
        A::Opacity { opacity } => {
            update_overlay_style(&app, |o| o.opacity = opacity)?;
            Ok(None)
        }
        A::ShowMine { on } => {
            update_overlay_style(&app, |o| o.show_my_transcript = on)?;
            Ok(Some(overlay_snapshot(&app).await))
        }
        A::Collapse { on } => {
            let ctl = app.state::<overlay::OverlayCtl>();
            ctl.set_collapsed(on);
            overlay::apply_style(&app, &ctl.style());
            Ok(Some(overlay_snapshot(&app).await))
        }
        A::Hide => {
            overlay::set_visible(&app, false);
            Ok(None)
        }
        A::Sync => Ok(Some(overlay_snapshot(&app).await)),
    }
}

/// Change the overlay's look from the overlay itself: clamped, saved, applied live.
fn update_overlay_style(app: &AppHandle, f: impl FnOnce(&mut Overlay)) -> Res<()> {
    let st = app.state::<AppState>();
    let (c, o) = {
        let mut cfg = st.cfg.lock().unwrap();
        f(&mut cfg.overlay);
        cfg.overlay = cfg.overlay.clone().clamped();
        (cfg.clone(), cfg.overlay.clone())
    };
    c.save(&Config::default_path()).map_err(err)?;
    overlay::apply_style(app, &o);
    Ok(())
}

async fn overlay_snapshot(app: &AppHandle) -> overlay::Snapshot {
    let st = app.state::<AppState>();
    let ctl = app.state::<overlay::OverlayCtl>();
    let style = ctl.style();
    let system = st.system.get();
    let profiles = match &system {
        Some(s) => s.memory.profiles().unwrap_or_default(),
        None => Vec::new(),
    };
    let size = [overlay::SizePreset::S, overlay::SizePreset::M, overlay::SizePreset::L, overlay::SizePreset::Xl]
        .into_iter()
        .find(|p| overlay::preset(*p) == (style.width, style.height));
    overlay::Snapshot {
        running: system.is_some(),
        capturing: system.as_ref().is_some_and(|s| s.pipeline.is_capturing()),
        profiles: profiles.into_iter().map(|p| overlay::ProfileRef { id: p.id, name: p.name }).collect(),
        answers_to: style.answers_to,
        live: st.display.overlay_live(),
        opacity: style.opacity,
        font_size: style.font_size,
        size,
        collapsed: ctl.is_collapsed(),
        show_my_transcript: style.show_my_transcript,
        notice: ctl.notice(),
    }
}

/// The overlay moved (dragged by its top bar, or placed by a style change): keep the spot,
/// debounced.
fn remember_overlay_position(app: &AppHandle, seq: &Arc<AtomicU64>) {
    let mine = seq.fetch_add(1, Ordering::SeqCst) + 1;
    let (app, seq) = (app.clone(), seq.clone());
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        if seq.load(Ordering::SeqCst) != mine {
            return;
        }
        let Some(w) = app.get_webview_window(overlay::LABEL) else { return };
        let (Ok(scale), Ok(pos)) = (w.scale_factor(), w.outer_position()) else { return };
        let p = pos.to_logical::<f64>(scale);
        let st = app.state::<AppState>();
        let c = {
            let mut cfg = st.cfg.lock().unwrap();
            cfg.overlay.position = Some((p.x.round() as i32, p.y.round() as i32));
            cfg.clone()
        };
        if let Err(e) = c.save(&Config::default_path()) {
            ssc_core::logbus::warn("ssc-agent", format!("overlay position not saved: {e}"));
        }
    });
}

#[tauri::command]
async fn set_secret(st: State<'_, AppState>, name: String, value: String) -> Res<()> {
    let key = settings::secret_key(&name).ok_or("unknown key")?;
    let v = value.trim();
    if v.is_empty() {
        st.secrets.delete(&key).map_err(err)?;
    } else {
        st.secrets.set(&key, &Secret::new(v)).map_err(err)?;
    }
    st.restart().await;
    Ok(())
}

async fn memory(st: &AppState) -> Res<Arc<ssc_memory::SqliteMemory>> {
    st.system.get().map(|s| s.memory.clone()).ok_or_else(|| "agent not running".into())
}

#[tauri::command]
async fn get_about_me(st: State<'_, AppState>) -> Res<Option<AboutMe>> {
    memory(&st).await?.about_me().map_err(err)
}

#[tauri::command]
async fn set_about_me(st: State<'_, AppState>, about: AboutMe) -> Res<()> {
    memory(&st).await?.set_about_me(&about).map(|_| ()).map_err(err)
}

#[tauri::command]
async fn list_profiles(st: State<'_, AppState>) -> Res<Vec<Profile>> {
    memory(&st).await?.profiles().map_err(err)
}

#[tauri::command]
async fn put_profile(st: State<'_, AppState>, profile: Profile) -> Res<()> {
    if profile.id.trim().is_empty() || profile.name.trim().is_empty() {
        return Err("Profile needs an id and a name.".into());
    }
    memory(&st).await?.put_profile(&profile).map(|_| ()).map_err(err)
}

#[derive(Serialize)]
struct DocView {
    id: String,
    name: String,
    chunks: usize,
    added_at: u64,
}

#[tauri::command]
async fn list_docs(st: State<'_, AppState>, profile: String) -> Res<Vec<DocView>> {
    let docs = memory(&st).await?.docs(&profile).map_err(err)?;
    Ok(docs
        .into_iter()
        .map(|d| DocView { id: d.id.to_string(), name: d.name, chunks: d.chunks, added_at: d.added_at })
        .collect())
}

#[tauri::command]
async fn upload_doc(st: State<'_, AppState>, profile: String, name: String, bytes: Vec<u8>) -> Res<usize> {
    let m = memory(&st).await?;
    // Parsing + embedding is CPU work: keep it off the UI thread.
    tauri::async_runtime::spawn_blocking(move || m.ingest_doc(&profile, &name, &bytes))
        .await
        .map_err(err)?
        .map(|d| d.chunks)
        .map_err(err)
}

#[tauri::command]
async fn delete_doc(st: State<'_, AppState>, id: String) -> Res<()> {
    let id = uuid::Uuid::parse_str(&id).map_err(err)?;
    memory(&st).await?.delete_doc(id).map_err(err)
}

// ---------- CR-24: standing instructions ----------

async fn pipeline(st: &AppState) -> Res<ssc_pipeline::Pipeline> {
    st.system.get().map(|s| s.pipeline.clone()).ok_or_else(|| "agent not running".into())
}

#[derive(Serialize)]
struct InstructionView {
    id: String,
    kind: &'static str,
    title: String,
    body: String,
    active: bool,
    has_image: bool,
    /// `data:image/jpeg;base64,…`
    thumb: Option<String>,
    created_at: u64,
}

fn instruction_view(i: ssc_memory::Instruction, active: bool) -> InstructionView {
    use base64::Engine;
    InstructionView {
        id: i.id.to_string(),
        kind: i.kind.as_str(),
        thumb: i
            .thumb
            .as_ref()
            .map(|t| format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(t))),
        title: i.title,
        body: i.body,
        active,
        has_image: i.has_image,
        created_at: i.created_at,
    }
}

fn parse_id(id: &str) -> Res<uuid::Uuid> {
    uuid::Uuid::parse_str(id).map_err(err)
}

#[tauri::command]
async fn list_instructions(st: State<'_, AppState>) -> Res<Vec<InstructionView>> {
    let list = pipeline(&st).await?.instructions().await.map_err(err)?;
    Ok(list.into_iter().map(|(i, on)| instruction_view(i, on)).collect())
}

#[tauri::command]
async fn add_instruction_text(st: State<'_, AppState>, title: Option<String>, text: String) -> Res<()> {
    let title = title.filter(|t| !t.trim().is_empty());
    pipeline(&st).await?.add_instruction_text(title, text).await.map(|_| ()).map_err(err)
}

#[tauri::command]
async fn add_instruction_file(st: State<'_, AppState>, name: String, bytes: Vec<u8>) -> Res<()> {
    pipeline(&st).await?.add_instruction_file(name, bytes).await.map(|_| ()).map_err(err)
}

#[tauri::command]
async fn set_instruction_active(st: State<'_, AppState>, id: String, active: bool) -> Res<()> {
    pipeline(&st).await?.set_instruction_active(parse_id(&id)?, active).await.map_err(err)
}

#[tauri::command]
async fn update_instruction(st: State<'_, AppState>, id: String, title: String, body: String) -> Res<()> {
    pipeline(&st).await?.update_instruction(parse_id(&id)?, title, body).await.map(|_| ()).map_err(err)
}

#[tauri::command]
async fn delete_instruction(st: State<'_, AppState>, id: String) -> Res<()> {
    pipeline(&st).await?.delete_instruction(parse_id(&id)?).await.map_err(err)
}

async fn toggle_capture_inner(app: &AppHandle, profile: Option<String>) -> Res<bool> {
    let st = app.state::<AppState>();
    let s = st.system.get().ok_or("agent not running")?;
    let capturing = if s.pipeline.is_capturing() {
        let p = s.pipeline.clone();
        // Summary + follow-up can take a while: don't hold the UI.
        tauri::async_runtime::spawn(async move {
            if let Err(e) = p.end_session(SessionEndReason::User).await {
                ssc_core::logbus::error("ssc-agent", format!("end session failed: {e}"));
            }
        });
        false
    } else {
        s.pipeline.start_session(profile).await.map_err(err)?;
        true
    };
    update_tray(app, capturing);
    Ok(capturing)
}

#[tauri::command]
async fn toggle_capture(app: AppHandle, profile: Option<String>) -> Res<bool> {
    toggle_capture_inner(&app, profile.filter(|p| !p.is_empty())).await
}

#[tauri::command]
async fn answer_now(st: State<'_, AppState>) -> Res<Option<String>> {
    Ok(st.system.get().and_then(|s| s.pipeline.answer_now()).map(|u| u.to_string()))
}

#[tauri::command]
async fn begin_pairing(st: State<'_, AppState>) -> Res<String> {
    // H3: a clone, so the up-to-90 s wait below never blocks hotkeys or get_state.
    let s = st.system.get().ok_or("agent not running")?;
    // The QR carries the LAN URL: wait for LAN TLS to settle so it is wss:// when available.
    ssc_pipeline::transport::wait_lan_tls_settled(&s.lan_tls, std::time::Duration::from_secs(90)).await;
    let qr = s.transport.begin_pairing().await.map_err(err)?;
    let pwa_url = st.cfg.lock().expect("lock").pwa_url.clone();
    ssc_crypto::qr::svg(&qr, pwa_url.as_deref()).map_err(err)
}

#[tauri::command]
async fn unpair(st: State<'_, AppState>) -> Res<()> {
    let _l = st.system.lifecycle().await;
    st.stop_locked().await;
    let revoked = revoke_device(&*st.secrets, &data_dir()).map_err(err);
    st.start_locked().await;
    revoked
}

#[tauri::command]
async fn debug_stats(st: State<'_, AppState>) -> Res<Vec<ssc_pipeline::StageStat>> {
    Ok(st.system.get().map(|s| s.pipeline.stage_stats()).unwrap_or_default())
}

#[tauri::command]
fn permission_checklist() -> Vec<permissions::Item> {
    permissions::checklist()
}

#[tauri::command]
fn request_permission(id: String) -> Res<()> {
    permissions::request(&id)
}

// ---------- tray + hotkeys ----------

fn update_tray(app: &AppHandle, capturing: bool) {
    if let Some(t) = app.tray_by_id(TRAY_ID) {
        let _ = t.set_tooltip(Some(if capturing { "Copilot: capturing" } else { "Copilot: idle" }));
    }
    if let Some(item) = app.try_state::<CaptureItem>() {
        let _ = item.0.set_text(if capturing { "Stop capture" } else { "Start capture" });
    }
}

struct CaptureItem(MenuItem<tauri::Wry>);

fn toggle_tray(app: &AppHandle) {
    let st = app.state::<AppState>();
    let visible = !st.tray_visible.load(Ordering::SeqCst);
    if let Some(t) = app.tray_by_id(TRAY_ID) {
        let _ = t.set_visible(visible);
        st.tray_visible.store(visible, Ordering::SeqCst);
    }
}

fn show_settings(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn on_hotkey(app: &AppHandle, action: Hotkey) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        match action {
            Hotkey::Capture => {
                let _ = toggle_capture_inner(&app, None).await;
            }
            Hotkey::Answer => {
                let st = app.state::<AppState>();
                if let Some(s) = st.system.get() {
                    s.pipeline.answer_now();
                }
            }
            Hotkey::Screen => {
                let st = app.state::<AppState>();
                if let Some(s) = st.system.get() {
                    s.pipeline.answer_from_screen();
                }
            }
            Hotkey::Instruction => {
                let st = app.state::<AppState>();
                if let Some(s) = st.system.get() {
                    // Failures are logged and shown on the phone by the pipeline.
                    let _ = s.pipeline.add_instruction_from_screen().await;
                }
            }
            Hotkey::StackAdd => {
                let st = app.state::<AppState>();
                if let Some(s) = st.system.get() {
                    // Failures (full, capture failed) are logged and shown on the phone.
                    let _ = s.pipeline.stack_add().await;
                }
            }
            Hotkey::Tray => toggle_tray(&app),
            Hotkey::Overlay => {
                overlay::toggle(&app);
            }
        }
    });
}

#[derive(Clone, Copy)]
enum Hotkey {
    Capture,
    Answer,
    /// CR-20: grab the focused window and answer what is on it.
    Screen,
    /// CR-24: save the focused window as a standing instruction and turn it on.
    Instruction,
    /// CR-25: add the focused window to the multi-capture stack.
    StackAdd,
    Tray,
    /// CR-26: show / hide the on-screen overlay.
    Overlay,
}

fn register_hotkeys(app: &AppHandle, cfg: &Config) -> Vec<(Shortcut, Hotkey)> {
    let mut out = Vec::new();
    for (spec, action) in [
        (&cfg.hotkeys.capture_toggle, Hotkey::Capture),
        (&cfg.hotkeys.answer_now, Hotkey::Answer),
        (&cfg.hotkeys.screen_answer, Hotkey::Screen),
        (&cfg.hotkeys.screen_instruction, Hotkey::Instruction),
        (&cfg.hotkeys.screen_stack_add, Hotkey::StackAdd),
        (&cfg.hotkeys.tray_toggle, Hotkey::Tray),
        (&cfg.hotkeys.overlay_toggle, Hotkey::Overlay),
    ] {
        match spec.parse::<Shortcut>() {
            Ok(s) => match app.global_shortcut().register(s) {
                Ok(()) => out.push((s, action)),
                Err(e) => ssc_core::logbus::error("ssc-agent", format!("hotkey {spec} could not be registered: {e}")),
            },
            Err(e) => ssc_core::logbus::error("ssc-agent", format!("hotkey {spec} invalid: {e}")),
        }
    }
    out
}

pub fn run() {
    let cfg = Config::load(&Config::default_path()).unwrap_or_else(|e| {
        ssc_core::logbus::warn("ssc-agent", format!("config invalid, using defaults: {e}"));
        Config::default()
    });
    let state = AppState {
        cfg: Mutex::new(cfg.clone()),
        system: Slot::default(),
        secrets: Arc::new(KeychainStore),
        tray_visible: AtomicBool::new(true),
        last_error: Mutex::new(None),
        download: Arc::default(),
        downloading: AtomicBool::new(false),
        handle: std::sync::OnceLock::new(),
        display: Arc::new(DisplayState::new(cfg.overlay.answers_to)),
    };
    let overlay_ctl = overlay::OverlayCtl::new(state.display.clone(), cfg.overlay.clone());
    let hotkeys: Arc<Mutex<Vec<(Shortcut, Hotkey)>>> = Arc::default();
    let hk = hotkeys.clone();
    // Must be the first plugin. A second launch (e.g. from a terminal while the menu-bar instance
    // runs) would fail to bind the LAN port; instead it hands over and exits, and the running
    // instance shows its window.
    let builder =
        tauri::Builder::default().plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| show_settings(app)));
    // CR-26: NSPanel support for the overlay.
    #[cfg(target_os = "macos")]
    let builder = builder.plugin(tauri_nspanel::init());
    builder
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(move |app, shortcut, event| {
                    if event.state() != ShortcutState::Pressed {
                        return;
                    }
                    let action = hk.lock().unwrap().iter().find(|(s, _)| s == shortcut).map(|(_, a)| *a);
                    if let Some(a) = action {
                        on_hotkey(app, a);
                    }
                })
                .build(),
        )
        .manage(state)
        .manage(overlay_ctl)
        .invoke_handler(tauri::generate_handler![
            get_state,
            save_config,
            set_secret,
            get_about_me,
            set_about_me,
            list_profiles,
            put_profile,
            list_docs,
            upload_doc,
            delete_doc,
            list_instructions,
            add_instruction_text,
            add_instruction_file,
            set_instruction_active,
            update_instruction,
            delete_instruction,
            toggle_capture,
            answer_now,
            begin_pairing,
            unpair,
            debug_stats,
            permission_checklist,
            request_permission,
            set_overlay,
            toggle_overlay,
            overlay_action
        ])
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let capture = MenuItem::with_id(app, "capture", "Start capture", true, None::<&str>)?;
            let answer = MenuItem::with_id(app, "answer", "Answer now", true, None::<&str>)?;
            let screen = MenuItem::with_id(app, "screen", "Answer from screen", true, None::<&str>)?;
            let instruction = MenuItem::with_id(app, "instruction", "Save screen as instruction", true, None::<&str>)?;
            let stack_add =
                MenuItem::with_id(app, "stack_add", "Add screen to stack (send from phone)", true, None::<&str>)?;
            let overlay_item = MenuItem::with_id(app, "overlay", "Show / hide overlay", true, None::<&str>)?;
            let open = MenuItem::with_id(app, "settings", "Settings…", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[&capture, &answer, &screen, &instruction, &stack_add, &overlay_item, &open, &quit],
            )?;
            app.manage(CaptureItem(capture));
            let mut tray = TrayIconBuilder::with_id(TRAY_ID).tooltip("Copilot: idle").menu(&menu).on_menu_event(
                |app, ev| match ev.id.as_ref() {
                    "capture" => on_hotkey(app, Hotkey::Capture),
                    "answer" => on_hotkey(app, Hotkey::Answer),
                    "screen" => on_hotkey(app, Hotkey::Screen),
                    "instruction" => on_hotkey(app, Hotkey::Instruction),
                    "stack_add" => on_hotkey(app, Hotkey::StackAdd),
                    "overlay" => on_hotkey(app, Hotkey::Overlay),
                    "settings" => show_settings(app),
                    "quit" => {
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            app.state::<AppState>().stop_system().await;
                            app.exit(0);
                        });
                    }
                    _ => {}
                },
            );
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;

            *hotkeys.lock().unwrap() = register_hotkeys(app.handle(), &cfg);

            // CR-26: the overlay panel exists from launch (hidden), so showing it is instant.
            match overlay::create(app.handle(), &cfg.overlay) {
                Ok(()) => {
                    if let Some(w) = app.get_webview_window(overlay::LABEL) {
                        let (app2, seq) = (app.handle().clone(), Arc::new(AtomicU64::new(0)));
                        w.on_window_event(move |e| {
                            if matches!(e, tauri::WindowEvent::Moved(_)) {
                                remember_overlay_position(&app2, &seq);
                            }
                        });
                    }
                    if cfg.overlay.answers_to.includes_overlay() {
                        overlay::set_visible(app.handle(), true);
                    }
                }
                Err(e) => ssc_core::logbus::error("ssc-agent", format!("overlay could not be created: {e}")),
            }

            // Closing the window hides it; the agent keeps running in the tray.
            if let Some(w) = app.get_webview_window("main") {
                let w2 = w.clone();
                w.on_window_event(move |e| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                        api.prevent_close();
                        let _ = w2.hide();
                    }
                });
            }
            // A launch is always by hand (no login item), and as a menu-bar-only app nothing would
            // be visible otherwise: show the settings window. Closing it hides to the tray.
            show_settings(app.handle());

            let handle = app.handle().clone();
            let _ = handle.state::<AppState>().handle.set(handle.clone());
            tauri::async_runtime::spawn(async move {
                handle.state::<AppState>().start_system().await;
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("tauri app failed");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_hotkeys_parse() {
        let h = Config::default().hotkeys;
        for spec in [
            &h.capture_toggle,
            &h.answer_now,
            &h.screen_answer,
            &h.screen_instruction,
            &h.screen_stack_add,
            &h.tray_toggle,
            &h.overlay_toggle,
        ] {
            assert!(spec.parse::<Shortcut>().is_ok(), "{spec}");
        }
    }
}
