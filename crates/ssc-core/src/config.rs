//! User settings, stored as TOML at `~/.ssc/config.toml`. Missing fields take defaults.
//! Model ids marked "verify" come from the spec and must be checked against the provider consoles.

use crate::protocol::Mode;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub mode: Mode,
    /// Mask card numbers, BVN/NIN-style ids and passwords before any cloud call.
    pub redaction: bool,
    /// Store transcripts in the session history (summaries are always stored).
    pub keep_transcripts: bool,
    /// Passive-mode timer in seconds; None = off (spec default).
    pub passive_timer_s: Option<u32>,
    /// e.g. "wss://relay.example.com". None = LAN only.
    pub relay_url: Option<String>,
    pub lan_port: u16,
    pub hotkeys: Hotkeys,
    pub models: Models,
    pub timeouts: Timeouts,
    pub groq_budget: GroqBudget,
    /// Below this decision confidence, the hotkey answer uses the strong model.
    pub decision_confidence_threshold: f64,
    /// Lines changed in a screen diff that count as a "big screen change" trigger.
    pub big_screen_change_lines: usize,
    /// Test builds only: allows the Gemini free tier (CR-5).
    pub testing: bool,
    /// Also mask emails when redaction is on (CR-5).
    pub redact_emails: bool,
    /// CR-4/CR-6: public host name whose DNS-only A record points at this PC's LAN IP, served as
    /// `wss://<lan_domain>:<lan_port>` with a Let's Encrypt certificate. None = self-signed / plain LAN.
    pub lan_domain: Option<String>,
    /// CR-9: Cloudflare zone id of `lan_domain`'s zone, for tokens without Zone:Read. None = look it up.
    pub lan_zone_id: Option<String>,
    /// CR-20: read the focused window continuously and let big screen changes trigger answers.
    /// Off by default: the screen hotkey (`hotkeys.screen_answer`) reads the screen on demand.
    pub screen_watch: bool,
    /// CR-19: where the phone app is hosted, e.g. "https://app.example.com/". When set, the QR is
    /// a link to it with the pairing payload in the fragment, so the phone's camera opens and pairs
    /// in one step. None = the QR holds the raw JSON (scan it from inside the app).
    pub pwa_url: Option<String>,
    /// CR-26: where answers are shown (phone, on-screen overlay, or both) and how the overlay looks.
    pub overlay: Overlay,
    /// CR-27: also transcribe the microphone while capturing (default on). Answers trigger on the
    /// call audio only; the mic adds the user's replies as "me:" context for follow-ups and the
    /// user's side of the summary. Its copies of the call audio are dropped (`echo`). Off saves a
    /// second STT stream.
    pub listen_mic: bool,
}

/// CR-26: where answer cards appear.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DisplayTarget {
    /// Only the phone (nothing on the PC screen). The default.
    #[default]
    Phone,
    /// Only the on-screen overlay (the phone still gets them while the overlay is hidden).
    Overlay,
    /// Both.
    Both,
}

impl DisplayTarget {
    pub fn includes_phone(self) -> bool {
        matches!(self, Self::Phone | Self::Both)
    }
    pub fn includes_overlay(self) -> bool {
        matches!(self, Self::Overlay | Self::Both)
    }
}

/// CR-26: the on-screen overlay (a click-through panel hidden from screen capture).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overlay {
    pub answers_to: DisplayTarget,
    /// Whole-panel opacity, 0.2–1.0.
    pub opacity: f64,
    /// Panel width in points, 280–900.
    pub width: u32,
    /// Panel height in points, 120–900.
    pub height: u32,
    /// Answer text size in points, 11–28.
    pub font_size: u32,
    /// Top-left corner in points (global screen coordinates) after the user moved it.
    /// None = top centre of the main display, under the camera.
    pub position: Option<(i32, i32)>,
    /// CR-27: show the user's own (mic) lines in the overlay transcript, labelled "You", besides
    /// the other side's. Display only: the mic is still transcribed for context when this is off.
    pub show_my_transcript: bool,
}

impl Overlay {
    /// Clamp every number into its range (a hand-edited config can't break the panel).
    pub fn clamped(mut self) -> Self {
        self.opacity = if self.opacity.is_finite() { self.opacity.clamp(0.2, 1.0) } else { 0.85 };
        self.width = self.width.clamp(280, 900);
        self.height = self.height.clamp(120, 900);
        self.font_size = self.font_size.clamp(11, 28);
        self
    }
}

impl Default for Overlay {
    fn default() -> Self {
        Self {
            answers_to: DisplayTarget::Phone,
            opacity: 0.85,
            width: 440,
            height: 320,
            font_size: 15,
            position: None,
            show_my_transcript: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    pub capture_toggle: String,
    pub answer_now: String,
    pub tray_toggle: String,
    /// CR-20: grab the focused window, send it to a vision model, answer now.
    pub screen_answer: String,
    /// CR-24: save the focused window as a standing instruction and turn it on.
    pub screen_instruction: String,
    /// CR-25: add the focused window to the multi-capture stack (sent from the phone).
    pub screen_stack_add: String,
    /// CR-26: show / hide the on-screen overlay. Hidden, its answers go to the phone.
    pub overlay_toggle: String,
    /// CR-28: teleprompter play / pause (shows the overlay's prompter). Always registered.
    pub prompter_play: String,
    /// CR-28: scroll back / forward, slower / faster. Registered only while the prompter is
    /// on screen, so the arrow keys stay yours the rest of the time.
    pub prompter_back: String,
    pub prompter_forward: String,
    pub prompter_slower: String,
    pub prompter_faster: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Models {
    pub groq_model: String,
    pub gemini_model: String,
    /// Strong-tier model, "provider/model". None = disabled.
    pub strong_model: Option<String>,
    pub ollama_url: String,
    pub local_answer_model: String,
    pub local_postcall_model: String,
    /// TypeSafe /v1/systemone base URL (direct host; gateways also work). Empty disables Jev.
    pub decision_cloud_base_url: String,
    pub decision_cloud_model: String,
    pub decision_local_model: String,
    /// Declared tier of the Gemini key. `free` is refused unless `testing` (CR-5).
    pub gemini_tier: GeminiTier,
    /// Base URL for a strong model whose provider isn't `anthropic`, `openai` or `groq` (CR-5).
    pub strong_base_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GeminiTier {
    #[default]
    Paid,
    Free,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Timeouts {
    pub decision_ms: u64,
    /// Consecutive Jev timeouts before switching to Tev1 4B.
    pub decision_failover_after: u32,
    pub first_token_ms: u64,
    /// Silence after speech that ends a question.
    pub question_silence_ms: u64,
    /// No second answer for the same question within this window.
    pub dedupe_window_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroqBudget {
    pub requests_per_min: u32,
    pub requests_per_day: u32,
    pub tokens_per_min: u32,
    pub tokens_per_day: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: Mode::Cloud,
            redaction: true,
            keep_transcripts: false,
            passive_timer_s: None,
            relay_url: None,
            lan_port: 47823,
            hotkeys: Hotkeys::default(),
            models: Models::default(),
            timeouts: Timeouts::default(),
            groq_budget: GroqBudget::default(),
            decision_confidence_threshold: 0.6,
            big_screen_change_lines: 15,
            testing: false,
            redact_emails: false,
            lan_domain: None,
            lan_zone_id: None,
            screen_watch: false,
            pwa_url: None,
            overlay: Overlay::default(),
            listen_mic: true,
        }
    }
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            capture_toggle: "CmdOrCtrl+Shift+Space".into(),
            answer_now: "CmdOrCtrl+Shift+A".into(),
            tray_toggle: "CmdOrCtrl+Shift+H".into(),
            // ⌥⇧S: ⌘⇧S is "Save As" in most Mac apps.
            screen_answer: "Alt+Shift+S".into(),
            screen_instruction: "Alt+Shift+I".into(),
            screen_stack_add: "Alt+Shift+A".into(),
            overlay_toggle: "Alt+Shift+O".into(),
            prompter_play: "Alt+Shift+P".into(),
            prompter_back: "Alt+Shift+Up".into(),
            prompter_forward: "Alt+Shift+Down".into(),
            prompter_slower: "Alt+Shift+Left".into(),
            prompter_faster: "Alt+Shift+Right".into(),
        }
    }
}

impl Default for Models {
    fn default() -> Self {
        Self {
            // CR-18, measured live 2026-11-18: fastest first token on Groq and best cue-rule pass rate.
            groq_model: "qwen/qwen3.8-27b".into(),
            // CR-18: gemini-2.5-flash-lite returns 404 on the OpenAI-compatible endpoint for new keys.
            gemini_model: "gemini-3.5-flash-lite".into(),
            // CR-8: off unless the `api.strong` key exists (the factory builds no strong tier without it).
            strong_model: Some("anthropic/claude-opus-5-5".into()),
            ollama_url: "http://127.0.0.1:11434".into(),
            local_answer_model: "gemma4:e2b".into(),   // verify
            local_postcall_model: "gemma4:12b".into(), // verify
            // Verified live 2026-11-17: `jev-1.14` is rejected; `jev-latest` resolves to `jev-1.14.0`.
            decision_cloud_base_url: "https://api.typesafe.ai".into(),
            decision_cloud_model: "jev-1.14.0".into(),
            decision_local_model: "tev1:4b".into(), // verify
            gemini_tier: GeminiTier::Paid,
            strong_base_url: None,
        }
    }
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            decision_ms: 800,
            decision_failover_after: 2,
            first_token_ms: 1000,
            question_silence_ms: 300,
            dedupe_window_ms: 5000,
        }
    }
}

impl Default for GroqBudget {
    fn default() -> Self {
        // Spec: 30 req/min, 1,000/day, 8K tokens/min, 200K tokens/day. Limits change; verify.
        Self { requests_per_min: 30, requests_per_day: 1000, tokens_per_min: 8000, tokens_per_day: 200_000 }
    }
}

/// `~/.ssc` (or `%USERPROFILE%\.ssc`). Overridable with `SSC_HOME`.
pub fn data_dir() -> PathBuf {
    if let Some(h) = std::env::var_os("SSC_HOME") {
        return PathBuf::from(h);
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).unwrap_or_else(|| ".".into());
    PathBuf::from(home).join(".ssc")
}

impl Config {
    pub fn default_path() -> PathBuf {
        data_dir().join("config.toml")
    }

    /// Load from `path`; a missing file gives defaults.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(s) => Ok(toml::from_str(&s)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, toml::to_string_pretty(self)?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_spec() {
        let c = Config::default();
        assert_eq!(c.mode, Mode::Cloud);
        assert_eq!(c.passive_timer_s, None);
        assert_eq!(c.timeouts.decision_ms, 800);
        assert_eq!(c.timeouts.decision_failover_after, 2);
        assert_eq!(c.timeouts.first_token_ms, 1000);
        assert!(!c.keep_transcripts);
        assert_eq!(c.models.gemini_tier, GeminiTier::Paid);
        assert!(!c.testing && !c.redact_emails && c.lan_domain.is_none());
    }

    #[test]
    fn cr26_overlay_defaults_parse_and_clamp() {
        // An older config without [overlay] keeps answers on the phone.
        let c: Config = toml::from_str("mode = \"cloud\"\n").unwrap();
        assert_eq!(c.overlay, Overlay::default());
        assert_eq!(c.overlay.answers_to, DisplayTarget::Phone);
        assert_eq!(c.hotkeys.overlay_toggle, "Alt+Shift+O");
        // CR-27: the mic is transcribed (for context) unless turned off.
        assert!(c.listen_mic);

        let c: Config =
            toml::from_str("[overlay]\nanswers_to = \"both\"\nopacity = 3.0\nwidth = 10\nposition = [40, 60]\n")
                .unwrap();
        assert_eq!(c.overlay.answers_to, DisplayTarget::Both);
        assert_eq!(c.overlay.position, Some((40, 60)));
        let o = c.overlay.clamped();
        assert_eq!((o.opacity, o.width, o.height, o.font_size), (1.0, 280, 320, 15));
        assert_eq!(Overlay { opacity: f64::NAN, ..Overlay::default() }.clamped().opacity, 0.85);

        for (t, phone, overlay) in [
            (DisplayTarget::Phone, true, false),
            (DisplayTarget::Overlay, false, true),
            (DisplayTarget::Both, true, true),
        ] {
            assert_eq!((t.includes_phone(), t.includes_overlay()), (phone, overlay), "{t:?}");
        }
    }

    #[test]
    fn cr5_cr6_fields_parse() {
        let c: Config = toml::from_str(
            "testing = true\nredact_emails = true\nlan_domain = \"relay.example.com\"\n[models]\ngemini_tier = \"free\"\nstrong_base_url = \"https://x/v1\"\n",
        )
        .unwrap();
        assert!(c.testing && c.redact_emails);
        assert_eq!(c.lan_domain.as_deref(), Some("relay.example.com"));
        assert_eq!(c.models.gemini_tier, GeminiTier::Free);
        assert_eq!(c.models.strong_base_url.as_deref(), Some("https://x/v1"));
    }

    #[test]
    fn roundtrip_and_partial_file() {
        let dir = std::env::temp_dir().join(format!("ssc-cfg-{}", uuid::Uuid::new_v4()));
        let path = dir.join("config.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        let c = Config { mode: Mode::Local, relay_url: Some("wss://relay.example.com".into()), ..Default::default() };
        c.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), c);
        std::fs::write(&path, "mode = \"local\"\n[timeouts]\ndecision_ms = 500\n").unwrap();
        let p = Config::load(&path).unwrap();
        assert_eq!(p.mode, Mode::Local);
        assert_eq!(p.timeouts.decision_ms, 500);
        assert_eq!(p.timeouts.first_token_ms, 1000);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
