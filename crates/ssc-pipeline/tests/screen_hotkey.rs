//! CR-20 screen hotkey: grab the focused window, answer what is on it.
//! - cloud: the image rides in the prompt, the window text too, the answer is a `screen` card;
//! - "again" reuses the same grab (no second capture), "shorter" asks for the answer line only;
//! - local-only: no image is even captured, the text is answered by the local model;
//! - continuous screen reading runs only with `screen_watch`.

mod common;

use common::*;
use ssc_core::Result;
use ssc_core::config::Config;
use ssc_core::mock::{MockDecision, MockTransport, decision_answer};
use ssc_core::protocol::*;
use ssc_core::timing::Timing;
use ssc_core::traits::{AnswerModel, ScreenSource};
use ssc_core::types::{PromptImage, ScreenGrab, ScreenNode, ScreenSnapshot, ScreenTextSource};
use ssc_pipeline::{Parts, Pipeline, Settings, TokioClock};
use ssc_router::{AnswerRouter, Route};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const QUESTION: &str = "Quiz 3: What is inference in AI?";
const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 0xFF, 0xD9];

/// A focused Word window holding a typed question. Counts grabs, snapshots and the image flag.
#[derive(Default)]
struct WordWindow {
    grabs: Mutex<Vec<bool>>,
    snapshots: AtomicUsize,
    /// Fail every grab like the lead's "no focused application".
    fail: bool,
    /// The window is read but the image capture fails (E).
    no_image: bool,
    /// CR-25: each capture's image and text end with its capture number (1, 2, …), so the
    /// order of a multi-capture stack is visible in the prompt.
    numbered: bool,
}

impl WordWindow {
    fn snap() -> ScreenSnapshot {
        ScreenSnapshot {
            app: "Microsoft Word".into(),
            window_title: "Quiz.docx".into(),
            nodes: vec![ScreenNode { role: "Text".into(), text: QUESTION.into(), bounds: None }],
            source: ScreenTextSource::Accessibility,
            captured_at_ms: 0,
        }
    }
}

impl ScreenSource for WordWindow {
    fn snapshot(&self) -> Result<ScreenSnapshot> {
        self.snapshots.fetch_add(1, Ordering::SeqCst);
        Ok(Self::snap())
    }
    fn grab(&self, image: bool) -> Result<ScreenGrab> {
        let n = {
            let mut g = self.grabs.lock().unwrap();
            g.push(image);
            g.len()
        };
        if self.fail {
            return Err(ssc_core::SscError::Unavailable("no focused application (AXError -25204)".into()));
        }
        let mut g = ScreenGrab::from_snapshot(Self::snap(), None);
        if self.numbered {
            g.text = format!("{QUESTION} part{n}");
        }
        if image && self.no_image {
            g.image_error = Some("ScreenCaptureKit capture failed: denied".into());
        } else if image {
            g.thumb = Some(vec![0xFF, 0xD8, 9, 0xFF, 0xD9]);
            g.window_size = Some((1440, 872));
            let mut data = JPEG.to_vec();
            if self.numbered {
                data.push(n as u8);
            }
            g.image = Some(PromptImage { mime: "image/jpeg".into(), data });
            g.image_size = Some((1600, 1000));
        }
        Ok(g)
    }
}

const SCREEN_ANSWER: &str =
    "Running a trained model on new data to get predictions\n---\nTraining learns the weights; inference uses them.\n";

struct Rig {
    pipeline: Pipeline,
    phone: PhoneMock,
    model: Arc<ScriptedAnswer>,
    screen: Arc<WordWindow>,
}

fn rig(mode: Mode, screen_watch: bool, responses: &[&str]) -> Rig {
    rig_with(mode, screen_watch, responses, false)
}

fn rig_window(mode: Mode, responses: &[&str], window: WordWindow) -> Rig {
    rig_full(mode, false, responses, window)
}

fn rig_with(mode: Mode, screen_watch: bool, responses: &[&str], fail_grabs: bool) -> Rig {
    rig_full(mode, screen_watch, responses, WordWindow { fail: fail_grabs, ..Default::default() })
}

fn rig_full(mode: Mode, screen_watch: bool, responses: &[&str], window: WordWindow) -> Rig {
    let clock = Arc::new(TokioClock::new(BASE_MS));
    let memory = seeded_memory(clock.clone());
    let model = Arc::new(ScriptedAnswer::new(
        if mode == Mode::Local { "ollama/mock" } else { "groq/mock-vision" },
        mode != Mode::Local,
        responses,
    ));
    let answers = AnswerRouter::new(
        mode,
        Some(ssc_redact::Options::default()),
        vec![Route::new(model.clone() as Arc<dyn AnswerModel>)],
        None,
    )
    .unwrap();
    let (pc, ph) = MockTransport::pair_with_clock(clock.clone());
    let phone = phone(Arc::new(ph), 12);
    let screen = Arc::new(window);
    let parts = Parts {
        screen: Some(screen.clone() as Arc<dyn ScreenSource>),
        audio: vec![],
        stt: None,
        decision: Arc::new(MockDecision::always(decision_answer(Intent::Technical, "sales"))),
        decisions_gate: Arc::new(|| true),
        answers: Arc::new(answers),
        postcall: Arc::new(ScriptedAnswer::new("strong/mock", true, &[SUMMARY_JSON, FOLLOWUP])),
        before_postcall: None,
        memory,
        transport: Arc::new(pc),
        rtt_ms: Arc::new(|| Some(40)),
        clock: clock.clone(),
        timing: Arc::new(Timing::new(1000)),
    };
    let mut settings = Settings::new(Config { mode, screen_watch, ..Config::default() });
    settings.screen_poll = Duration::from_millis(250);
    Rig { pipeline: Pipeline::new(parts, settings), phone, model, screen }
}

async fn wait_end(r: &mut Rig) -> AnswerEnd {
    let env = r.phone.wait_for("answer.end", |m| matches!(m, Message::AnswerEnd(_))).await;
    let Message::AnswerEnd(e) = env.message else { unreachable!() };
    e
}

#[tokio::test(start_paused = true)]
async fn cloud_screen_hotkey_sends_the_image_and_window_text_and_streams_a_screen_card() {
    let mut r = rig(Mode::Cloud, false, &[SCREEN_ANSWER, SCREEN_ANSWER, "Running a trained model\n"]);
    // No session needed.
    let id = r.pipeline.answer_from_screen().expect("screen reader present");

    let env = r.phone.wait_for("answer.start", |m| matches!(m, Message::AnswerStart(_))).await;
    let Message::AnswerStart(s) = env.message else { unreachable!() };
    assert_eq!((s.answer_id, s.trigger, s.format), (id, Trigger::Hotkey, AnswerFormat::Screen));
    let end = wait_end(&mut r).await;
    assert_eq!(end.reason, AnswerEndReason::Done);

    let got = r.phone.got.lock().unwrap().clone();
    let text = |b: Block| -> String {
        got.iter()
            .filter_map(|e| match &e.message {
                Message::AnswerDelta(d) if d.answer_id == id && d.block == b => Some(d.text.clone()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(text(Block::Cue).trim(), "Running a trained model on new data to get predictions");
    assert!(text(Block::Detail).contains("Training learns the weights"));

    {
        let prompts = r.model.prompts.lock().unwrap();
        let p = &prompts[0];
        assert_eq!(p.images.len(), 1, "the screenshot rides along in cloud mode");
        assert_eq!(p.images[0].data, JPEG);
        assert!(p.dynamic.contains(QUESTION), "window text reaches the model:\n{}", p.dynamic);
        assert!(p.dynamic.contains("Microsoft Word — Quiz.docx"));
        assert!(p.prefix.contains("pressed the screen hotkey"), "screen.v6 prompt");
    }
    assert_eq!(*r.screen.grabs.lock().unwrap(), vec![true]);

    // "Again" reuses the same grab: no second capture, same image.
    r.phone.send(None, Command::Regenerate { answer_id: id }).await;
    let env =
        r.phone.wait_for("answer.start (again)", |m| matches!(m, Message::AnswerStart(s) if s.answer_id != id)).await;
    let Message::AnswerStart(again) = env.message else { unreachable!() };
    assert_eq!((again.format, again.trigger), (AnswerFormat::Screen, Trigger::Command));
    wait_end(&mut r).await;
    // "Shorter": answer line only.
    r.phone.send(None, Command::Shorter { answer_id: again.answer_id }).await;
    r.phone
        .wait_for(
            "answer.start (shorter)",
            |m| matches!(m, Message::AnswerStart(s) if s.answer_id != id && s.answer_id != again.answer_id),
        )
        .await;
    wait_end(&mut r).await;

    assert_eq!(r.screen.grabs.lock().unwrap().len(), 1, "commands reuse the grab");
    let prompts = r.model.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 3);
    assert!(prompts.iter().all(|p| p.images.len() == 1 && p.images[0].data == JPEG));
    assert!(prompts[2].dynamic.contains("output only the first line"), "{}", prompts[2].dynamic);
    // Continuous screen reading stayed off.
    assert_eq!(r.screen.snapshots.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn local_only_never_captures_an_image_and_answers_from_text() {
    let mut r = rig(Mode::Local, false, &[SCREEN_ANSWER]);
    r.pipeline.answer_from_screen().unwrap();
    let env = r.phone.wait_for("answer.start", |m| matches!(m, Message::AnswerStart(_))).await;
    let Message::AnswerStart(s) = env.message else { unreachable!() };
    assert_eq!(s.format, AnswerFormat::Screen);
    assert!(s.model.starts_with("ollama/"));
    wait_end(&mut r).await;
    assert_eq!(*r.screen.grabs.lock().unwrap(), vec![false], "local-only asks for text only");
    let prompts = r.model.prompts.lock().unwrap();
    assert!(prompts[0].images.is_empty());
    assert!(prompts[0].dynamic.contains(QUESTION));
}

#[tokio::test(start_paused = true)]
async fn screen_watch_gates_continuous_screen_reading() {
    let r = rig(Mode::Cloud, false, &[]);
    r.pipeline.start_session(None).await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(r.screen.snapshots.load(Ordering::SeqCst), 0, "off by default");

    let r = rig(Mode::Cloud, true, &[]);
    r.pipeline.start_session(None).await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(r.screen.snapshots.load(Ordering::SeqCst) >= 2, "on: polled");
}

/// CR-21: the phone's "Read screen" button is the screen hotkey.
#[tokio::test(start_paused = true)]
async fn phone_screen_command_reads_the_screen_and_answers() {
    let mut r = rig(Mode::Cloud, false, &[SCREEN_ANSWER]);
    r.phone.send(None, Command::Screen).await;
    let env = r.phone.wait_for("answer.start", |m| matches!(m, Message::AnswerStart(_))).await;
    let Message::AnswerStart(s) = env.message else { unreachable!() };
    assert_eq!((s.format, s.trigger), (AnswerFormat::Screen, Trigger::Hotkey));
    assert_eq!(wait_end(&mut r).await.reason, AnswerEndReason::Done);
    assert_eq!(*r.screen.grabs.lock().unwrap(), vec![true]);
    assert_eq!(r.model.prompts.lock().unwrap()[0].images.len(), 1);
}

/// CR-23: a failed screen read shows up in agent.status (via the agent's provider) and in the
/// agent.log backlog the phone gets on agent.sync.
#[tokio::test(start_paused = true)]
async fn failed_screen_read_reaches_the_phone_status_and_logs() {
    let mut r = rig_with(Mode::Cloud, false, &[], true);
    r.pipeline.set_status_provider(Arc::new(|h: &ssc_pipeline::PipelineHealth| {
        let (health, summary) = match &h.last_grab {
            Some((_, CheckState::Error, d)) => (Health::Error, format!("Last screen read: {d}")),
            _ => (Health::Ok, "All good".to_string()),
        };
        AgentStatus { health, summary, checks: vec![], capturing: h.capturing, t: 0 }
    }));
    let first = r.phone.wait_for("initial status", |m| matches!(m, Message::AgentStatus(_))).await;
    let Message::AgentStatus(s) = first.message else { unreachable!() };
    assert_eq!(s.health, Health::Ok);

    r.pipeline.answer_from_screen().unwrap();
    let env =
        r.phone.wait_for("error status", |m| matches!(m, Message::AgentStatus(s) if s.health == Health::Error)).await;
    let Message::AgentStatus(s) = env.message else { unreachable!() };
    assert!(s.summary.contains("no focused application"), "{}", s.summary);
    // The card closes with an error instead of hanging, and the log line streams live
    // (the batch goes out 0.5 s after the line).
    tokio::time::sleep(Duration::from_secs(1)).await;
    {
        let got = r.phone.got.lock().unwrap();
        assert!(got.iter().any(|e| matches!(&e.message, Message::AnswerEnd(x) if x.reason == AnswerEndReason::Error)));
        assert!(got.iter().any(|e| matches!(&e.message, Message::AgentLog(l)
            if l.entries.iter().any(|e| e.level == LogLevel::Error && e.text.contains("could not capture the screen")))));
    }
    r.phone.send(None, Command::AgentSync).await;
    r.phone.wait_for("status on sync", |m| matches!(m, Message::AgentStatus(_))).await;
    let env = r.phone.wait_for("backlog", |m| matches!(m, Message::AgentLog(l) if l.entries.len() > 1 || l.entries.iter().any(|e| e.text.contains("focused window")))).await;
    let Message::AgentLog(b) = env.message else { unreachable!() };
    assert!(b.entries.iter().any(|e| e.text.contains("could not capture the screen")));
    // Never prompts or screen text in the log feed.
    assert!(b.entries.iter().all(|e| !e.text.contains("===== PREFIX")));
}

/// B: the card shows what was captured. E: a failed image capture is an error card, never an
/// answer guessed from the window text (no model call).
#[tokio::test(start_paused = true)]
async fn thumbnail_rides_on_the_card_and_a_failed_capture_says_so() {
    let mut r = rig(Mode::Cloud, false, &[SCREEN_ANSWER]);
    r.pipeline.answer_from_screen().unwrap();
    let env = r.phone.wait_for("answer.start", |m| matches!(m, Message::AnswerStart(_))).await;
    let Message::AnswerStart(s) = env.message else { unreachable!() };
    assert_eq!(s.thumb.as_deref(), Some("data:image/jpeg;base64,/9gJ/9k="));
    wait_end(&mut r).await;

    let mut r = rig_window(Mode::Cloud, &[SCREEN_ANSWER], WordWindow { no_image: true, ..Default::default() });
    r.pipeline.answer_from_screen().unwrap();
    let end = wait_end(&mut r).await;
    assert_eq!(end.reason, AnswerEndReason::Error);
    let got = r.phone.got.lock().unwrap().clone();
    let card: String = got
        .iter()
        .filter_map(|e| match &e.message {
            Message::AnswerDelta(d) => Some(d.text.clone()),
            _ => None,
        })
        .collect();
    assert!(card.starts_with("Couldn't capture the screen: ScreenCaptureKit capture failed"), "{card}");
    assert!(r.model.prompts.lock().unwrap().is_empty(), "no answer guessed from text");
}

/// G: a follow-up on a screen card asks about the same screenshot, with the earlier answer.
#[tokio::test(start_paused = true)]
async fn follow_up_on_a_screen_card_keeps_the_screenshot_and_the_answer() {
    let mut r = rig(Mode::Cloud, false, &[SCREEN_ANSWER, "Because it runs a trained model.\n"]);
    let id = r.pipeline.answer_from_screen().unwrap();
    wait_end(&mut r).await;
    r.phone.send(None, Command::Followup { answer_id: Some(id), text: "why is that the answer?".into() }).await;
    let env = r.phone.wait_for("follow-up start", |m| matches!(m, Message::AnswerStart(s) if s.answer_id != id)).await;
    let Message::AnswerStart(s) = env.message else { unreachable!() };
    assert_eq!(s.format, AnswerFormat::Screen);
    wait_end(&mut r).await;
    assert_eq!(r.screen.grabs.lock().unwrap().len(), 1, "no new capture");
    let prompts = r.model.prompts.lock().unwrap();
    let p = &prompts[1];
    assert_eq!(p.images.len(), 1, "same screenshot");
    assert_eq!(p.images[0].data, JPEG);
    assert!(p.dynamic.contains("The user asks: why is that the answer?"), "{}", p.dynamic);
    assert!(p.dynamic.contains("Running a trained model on new data"), "earlier answer quoted:\n{}", p.dynamic);
}

// ---------- CR-25: multi-capture stack ----------

fn numbered(mode: Mode, responses: &[&str]) -> Rig {
    rig_window(mode, responses, WordWindow { numbered: true, ..Default::default() })
}

/// The next `screen.stack` with `n` items (a full one may come in several parts: the items of
/// one rev are gathered).
async fn wait_stack(r: &mut Rig, n: usize) -> (Vec<StackItem>, Option<String>) {
    loop {
        let env = r.phone.wait_for("screen.stack", |m| matches!(m, Message::ScreenStack(_))).await;
        let Message::ScreenStack(first) = env.message else { unreachable!() };
        let (mut items, notice) = (first.items, first.notice);
        for _ in 1..first.parts {
            let env = r.phone.wait_for("screen.stack part", |m| matches!(m, Message::ScreenStack(_))).await;
            let Message::ScreenStack(p) = env.message else { unreachable!() };
            assert_eq!(p.rev, first.rev);
            items.extend(p.items);
        }
        if items.len() == n {
            return (items, notice);
        }
    }
}

fn img(n: u8) -> Vec<u8> {
    let mut d = JPEG.to_vec();
    d.push(n);
    d
}

#[tokio::test(start_paused = true)]
async fn stack_captures_then_answers_them_together_with_the_typed_question() {
    let mut r = numbered(Mode::Cloud, &[SCREEN_ANSWER, SCREEN_ANSWER]);
    // From the phone and from the PC hotkey alike.
    r.phone.send(None, Command::StackAdd).await;
    let (items, notice) = wait_stack(&mut r, 1).await;
    assert!(notice.is_none());
    assert_eq!(items[0].title, "Microsoft Word — Quiz.docx");
    assert_eq!(items[0].thumb.as_deref(), Some("data:image/jpeg;base64,/9gJ/9k="));
    r.pipeline.stack_add().await.unwrap();
    wait_stack(&mut r, 2).await;
    r.phone.send(None, Command::StackAdd).await;
    let (items, _) = wait_stack(&mut r, 3).await;
    assert!(r.model.prompts.lock().unwrap().is_empty(), "nothing is answered while capturing");

    // Drop the middle capture, then send with a question.
    r.phone.send(None, Command::StackRemove { id: items[1].id }).await;
    let (left, _) = wait_stack(&mut r, 2).await;
    assert_eq!(left.iter().map(|i| i.id).collect::<Vec<_>>(), vec![items[0].id, items[2].id]);
    r.phone.send(None, Command::StackSend { text: Some("  what does it print?  ".into()) }).await;

    let env = r.phone.wait_for("answer.start", |m| matches!(m, Message::AnswerStart(_))).await;
    let Message::AnswerStart(s) = env.message else { unreachable!() };
    assert_eq!((s.format, s.trigger, s.shots), (AnswerFormat::Screen, Trigger::Command, Some(2)));
    assert_eq!(s.thumb.as_deref(), Some("data:image/jpeg;base64,/9gJ/9k="), "the first capture's thumbnail");
    let id = s.answer_id;
    assert_eq!(wait_end(&mut r).await.reason, AnswerEndReason::Done);
    // The stack was emptied (and the phone told) before the answer.
    assert!(
        r.phone
            .got
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(&e.message, Message::ScreenStack(st) if st.items.is_empty()))
    );

    {
        let prompts = r.model.prompts.lock().unwrap();
        let p = &prompts[0];
        assert_eq!(
            p.images.iter().map(|i| i.data.clone()).collect::<Vec<_>>(),
            vec![img(1), img(3)],
            "in capture order"
        );
        assert!(p.dynamic.contains("2 screen captures, in the order the user took them:"), "{}", p.dynamic);
        assert!(p.dynamic.contains("The user asks: what does it print?"), "{}", p.dynamic);
        assert!(p.dynamic.contains("[Capture 1: Microsoft Word — Quiz.docx]") && p.dynamic.contains("part1"));
        assert!(p.dynamic.contains("[Capture 2: Microsoft Word — Quiz.docx]") && p.dynamic.contains("part3"));
        assert!(!p.dynamic.contains("part2"), "the removed capture is gone");
        assert!(p.prefix.contains("Several captures: read them together"), "screen.v6");
    }

    // "Again" keeps both captures and the typed question; no new capture.
    r.phone.send(None, Command::Regenerate { answer_id: id }).await;
    let env = r.phone.wait_for("again", |m| matches!(m, Message::AnswerStart(s) if s.answer_id != id)).await;
    let Message::AnswerStart(again) = env.message else { unreachable!() };
    assert_eq!(again.shots, Some(2));
    wait_end(&mut r).await;
    assert_eq!(r.screen.grabs.lock().unwrap().len(), 3);
    let prompts = r.model.prompts.lock().unwrap();
    assert_eq!(prompts[1].images.len(), 2);
    assert!(prompts[1].dynamic.contains("The user asks: what does it print?"), "{}", prompts[1].dynamic);
}

#[tokio::test(start_paused = true)]
async fn stack_full_empty_and_failed_captures_tell_the_phone() {
    let mut r = numbered(Mode::Cloud, &[]);
    for k in 1..=ssc_pipeline::stack::MAX_STACK {
        r.pipeline.stack_add().await.unwrap();
        wait_stack(&mut r, k).await;
    }
    r.phone.send(None, Command::StackAdd).await;
    let (items, notice) = wait_stack(&mut r, ssc_pipeline::stack::MAX_STACK).await;
    assert_eq!(items.len(), 6);
    assert_eq!(notice.as_deref(), Some("The stack is full (6 captures). Send it or remove one."));
    assert_eq!(r.screen.grabs.lock().unwrap().len(), 6, "no capture when full");

    r.phone.send(None, Command::StackClear).await;
    wait_stack(&mut r, 0).await;
    r.phone.send(None, Command::StackSend { text: None }).await;
    let (_, notice) = wait_stack(&mut r, 0).await;
    assert_eq!(notice.as_deref(), Some("The stack is empty: add a capture first."));
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(r.model.prompts.lock().unwrap().is_empty());
    assert!(!r.phone.got.lock().unwrap().iter().any(|e| matches!(e.message, Message::AnswerStart(_))));

    // Cloud mode without an image: not added, and the phone is told why.
    let mut r = rig_window(Mode::Cloud, &[], WordWindow { no_image: true, ..Default::default() });
    r.phone.send(None, Command::StackAdd).await;
    let (_, notice) = wait_stack(&mut r, 0).await;
    assert!(notice.unwrap().starts_with("Couldn't capture the screen: ScreenCaptureKit capture failed"));
    assert!(r.pipeline.stack_add().await.is_err());
}

#[tokio::test(start_paused = true)]
async fn local_only_stack_sends_the_window_text_and_no_images() {
    let mut r = numbered(Mode::Local, &[SCREEN_ANSWER]);
    r.pipeline.stack_add().await.unwrap();
    r.pipeline.stack_add().await.unwrap();
    let (items, _) = wait_stack(&mut r, 2).await;
    assert!(items.iter().all(|i| i.thumb.is_none()), "nothing captured as an image");
    let id = r.pipeline.stack_send(None).await.expect("two captures");
    let end = wait_end(&mut r).await;
    assert_eq!(end.answer_id, id);
    assert_eq!(*r.screen.grabs.lock().unwrap(), vec![false, false]);
    let prompts = r.model.prompts.lock().unwrap();
    assert!(prompts[0].images.is_empty());
    assert!(prompts[0].dynamic.contains("part1") && prompts[0].dynamic.contains("part2"));
}
