//! CR-26: where answer cards are shown, the phone, the on-screen overlay, or both.
//!
//! [`DisplayTee`] sits between the pipeline and the phone transport. Answer frames
//! (`answer.start` / `answer.delta` / `answer.end`) go to the overlay and/or the phone per
//! [`DisplayState`]. Every other message (status, logs, lists, summaries) goes to the phone
//! only, and while the overlay is live the state it shows (status, session, transcript,
//! instruction list, screen stack) is mirrored to it. The overlay is a local broadcast the agent
//! forwards into its overlay window.
//!
//! The overlay also sends commands: [`DisplayTee::inject`] feeds a [`Command`] into the same
//! stream the phone's commands arrive on, so every action runs through the one command handler.
//!
//! Safety rule: the phone also gets answers whenever the overlay can't show them, i.e. it is
//! hidden, or its capture self-test found it visible to screen capture. An answer is never
//! routed to nowhere.

use async_trait::async_trait;
use ssc_core::config::DisplayTarget;
use ssc_core::protocol::{Command, Envelope, Message};
use ssc_core::traits::Transport;
use ssc_core::{Result, SscError};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;

/// Overlay feed depth. A full answer is a start, tens of deltas and an end; a stalled overlay
/// webview only loses its own frames (broadcast lag), never blocks the pipeline.
const OVERLAY_QUEUE: usize = 512;

/// Shared, live-switchable display settings. The agent owns it and keeps it across system
/// restarts; the tee reads it on every send.
#[derive(Debug)]
pub struct DisplayState {
    target: AtomicU8,
    /// The overlay is on screen and passed its capture self-test.
    overlay_live: AtomicBool,
}

impl DisplayState {
    pub fn new(target: DisplayTarget) -> Self {
        Self { target: AtomicU8::new(encode(target)), overlay_live: AtomicBool::new(false) }
    }
    pub fn target(&self) -> DisplayTarget {
        decode(self.target.load(Ordering::SeqCst))
    }
    pub fn set_target(&self, t: DisplayTarget) {
        self.target.store(encode(t), Ordering::SeqCst);
    }
    pub fn overlay_live(&self) -> bool {
        self.overlay_live.load(Ordering::SeqCst)
    }
    pub fn set_overlay_live(&self, live: bool) {
        self.overlay_live.store(live, Ordering::SeqCst);
    }
}

fn encode(t: DisplayTarget) -> u8 {
    match t {
        DisplayTarget::Phone => 0,
        DisplayTarget::Overlay => 1,
        DisplayTarget::Both => 2,
    }
}

fn decode(v: u8) -> DisplayTarget {
    match v {
        1 => DisplayTarget::Overlay,
        2 => DisplayTarget::Both,
        _ => DisplayTarget::Phone,
    }
}

/// Commands the overlay queues before the pipeline reads them.
const INJECT_QUEUE: usize = 64;

/// Where one message goes: `(phone, overlay)`. Pure; the whole routing policy is here.
pub fn route(msg: &Message, target: DisplayTarget, overlay_live: bool) -> (bool, bool) {
    let is_answer = matches!(msg, Message::AnswerStart(_) | Message::AnswerDelta(_) | Message::AnswerEnd(_));
    if !is_answer {
        // The overlay's controls need the agent's state; only while it is proven hidden.
        let state = matches!(
            msg,
            Message::AgentStatus(_)
                | Message::SessionStart(_)
                | Message::SessionEnd(_)
                | Message::TranscriptPartial(_)
                | Message::InstructionList(_)
                | Message::ScreenStack(_)
        );
        return (true, state && overlay_live);
    }
    let overlay = target.includes_overlay() && overlay_live;
    let phone = target.includes_phone() || !overlay;
    (phone, overlay)
}

pub struct DisplayTee {
    phone: Arc<dyn Transport>,
    state: Arc<DisplayState>,
    overlay: broadcast::Sender<Message>,
    /// Set once the pipeline takes the incoming stream.
    injector: Mutex<Option<mpsc::Sender<Envelope>>>,
}

impl DisplayTee {
    pub fn new(phone: Arc<dyn Transport>, state: Arc<DisplayState>) -> Self {
        Self { phone, state, overlay: broadcast::channel(OVERLAY_QUEUE).0, injector: Mutex::new(None) }
    }

    /// Run a command from the overlay exactly as if the phone had sent it.
    pub fn inject(&self, command: Command) -> Result<()> {
        let tx = self.injector.lock().unwrap().clone();
        let tx = tx.ok_or_else(|| SscError::Unavailable("the agent isn't taking commands yet".into()))?;
        let env = Envelope { seq: 0, ts: 0, session_id: None, message: Message::Command(command) };
        tx.try_send(env).map_err(|e| SscError::Unavailable(format!("command not queued: {e}")))
    }

    /// Answer frames routed to the overlay, in order.
    pub fn subscribe(&self) -> broadcast::Receiver<Message> {
        self.overlay.subscribe()
    }

    pub fn state(&self) -> &Arc<DisplayState> {
        &self.state
    }
}

#[async_trait]
impl Transport for DisplayTee {
    async fn send(&self, session_id: Option<Uuid>, message: Message) -> Result<()> {
        let (to_phone, to_overlay) = route(&message, self.state.target(), self.state.overlay_live());
        // `send` on a broadcast fails only when no overlay window is listening.
        let shown = to_overlay && self.overlay.send(message.clone()).is_ok();
        if !to_phone {
            return if shown { Ok(()) } else { self.phone.send(session_id, message).await };
        }
        match self.phone.send(session_id, message).await {
            // No phone connected is fine when the overlay showed it.
            Err(SscError::Unavailable(_)) if shown => Ok(()),
            r => r,
        }
    }

    /// The phone's commands and the overlay's, merged. Taken once, like any transport's.
    fn take_incoming(&self) -> Option<mpsc::Receiver<Envelope>> {
        let mut slot = self.injector.lock().unwrap();
        if slot.is_some() {
            return None;
        }
        let (tx, rx) = mpsc::channel(INJECT_QUEUE);
        if let Some(mut phone) = self.phone.take_incoming() {
            let tx = tx.clone();
            tokio::spawn(async move {
                while let Some(env) = phone.recv().await {
                    if tx.send(env).await.is_err() {
                        break;
                    }
                }
            });
        }
        *slot = Some(tx);
        Some(rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssc_core::protocol::{AgentLog, AnswerDelta, Block};
    use std::sync::Mutex;

    fn delta() -> Message {
        Message::AnswerDelta(AnswerDelta { answer_id: Uuid::nil(), block: Block::Cue, text: "hi".into() })
    }
    fn log() -> Message {
        Message::AgentLog(AgentLog { entries: vec![] })
    }
    fn stack() -> Message {
        serde_json::from_value(serde_json::json!({"type": "screen.stack", "payload": {"rev": 1, "part": 0, "parts": 1, "items": [], "max": 6}}))
            .expect("screen.stack fixture")
    }

    #[test]
    fn routing_table() {
        use DisplayTarget::*;
        // (target, overlay_live) → (phone, overlay) for an answer frame.
        let cases = [
            (Phone, true, (true, false)),
            (Phone, false, (true, false)),
            (Overlay, true, (false, true)),
            // Hidden or failed self-test: the phone takes over.
            (Overlay, false, (true, false)),
            (Both, true, (true, true)),
            (Both, false, (true, false)),
        ];
        for (t, live, want) in cases {
            assert_eq!(route(&delta(), t, live), want, "{t:?} live={live}");
            // Logs stay on the phone only.
            assert_eq!(route(&log(), t, live), (true, false), "{t:?} live={live}");
            // The overlay's state is mirrored only while it's live, whatever the answer target.
            assert_eq!(route(&stack(), t, live), (true, live), "{t:?} live={live}");
        }
    }

    #[derive(Default)]
    struct Phone {
        sent: Mutex<Vec<Message>>,
        offline: bool,
    }

    #[async_trait]
    impl Transport for Phone {
        async fn send(&self, _: Option<Uuid>, m: Message) -> Result<()> {
            if self.offline {
                return Err(SscError::Unavailable("no phone".into()));
            }
            self.sent.lock().unwrap().push(m);
            Ok(())
        }
        fn take_incoming(&self) -> Option<mpsc::Receiver<Envelope>> {
            None
        }
    }

    #[tokio::test]
    async fn tee_follows_live_state() {
        let phone = Arc::new(Phone::default());
        let state = Arc::new(DisplayState::new(DisplayTarget::Overlay));
        let tee = DisplayTee::new(phone.clone(), state.clone());
        let mut rx = tee.subscribe();

        // Overlay hidden: the phone gets it.
        tee.send(None, delta()).await.unwrap();
        assert_eq!(phone.sent.lock().unwrap().len(), 1);
        assert!(rx.try_recv().is_err());

        // Overlay live: only the overlay gets it; logs still go to the phone.
        state.set_overlay_live(true);
        tee.send(None, delta()).await.unwrap();
        tee.send(None, log()).await.unwrap();
        assert_eq!(rx.try_recv().unwrap(), delta());
        assert!(rx.try_recv().is_err());
        assert_eq!(phone.sent.lock().unwrap().len(), 2);

        // Switched to the phone mid-call, no restart.
        state.set_target(DisplayTarget::Phone);
        tee.send(None, delta()).await.unwrap();
        assert!(rx.try_recv().is_err());
        assert_eq!(phone.sent.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn no_phone_is_ok_when_overlay_showed_it() {
        let phone = Arc::new(Phone { offline: true, ..Phone::default() });
        let state = Arc::new(DisplayState::new(DisplayTarget::Both));
        state.set_overlay_live(true);
        let tee = DisplayTee::new(phone, state.clone());
        let _rx = tee.subscribe();
        tee.send(None, delta()).await.unwrap();
        // Not an answer: the phone's error comes through as before.
        assert!(tee.send(None, log()).await.is_err());
        // Overlay "live" but no window listening: the phone's error comes through.
        drop(_rx);
        assert!(tee.send(None, delta()).await.is_err());
    }

    #[tokio::test]
    async fn overlay_commands_join_the_phone_stream() {
        struct WithIncoming(Mutex<Option<mpsc::Receiver<Envelope>>>);
        #[async_trait]
        impl Transport for WithIncoming {
            async fn send(&self, _: Option<Uuid>, _: Message) -> Result<()> {
                Ok(())
            }
            fn take_incoming(&self) -> Option<mpsc::Receiver<Envelope>> {
                self.0.lock().unwrap().take()
            }
        }
        let (phone_tx, phone_rx) = mpsc::channel(4);
        let tee = DisplayTee::new(
            Arc::new(WithIncoming(Mutex::new(Some(phone_rx)))),
            Arc::new(DisplayState::new(DisplayTarget::Phone)),
        );
        // Before the pipeline takes the stream there is nowhere to send.
        assert!(tee.inject(Command::Screen).is_err());
        let mut rx = tee.take_incoming().expect("stream");
        assert!(tee.take_incoming().is_none(), "taken once");

        tee.inject(Command::Screen).unwrap();
        let env = rx.recv().await.unwrap();
        assert!(matches!(env.message, Message::Command(Command::Screen)));

        let phone_cmd = Envelope { seq: 7, ts: 1, session_id: None, message: Message::Command(Command::AgentSync) };
        phone_tx.send(phone_cmd).await.unwrap();
        let env = rx.recv().await.unwrap();
        assert!(matches!(env.message, Message::Command(Command::AgentSync)));
    }
}
