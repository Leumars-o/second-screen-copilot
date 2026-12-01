//! CR-24 standing instructions through the pipeline:
//! - added from the phone (typed or "from PC screen", one step), each is on at once and reaches
//!   every live answer's prefix; screenshots ride as images before the screen being answered;
//! - off / delete / edit take effect on the next answer;
//! - ending the capture session turns every instruction off, but they stay saved;
//! - local-only sends screenshots as their window text, never as images;
//! - a failed capture saves nothing and tells the phone why.

mod common;

use common::*;
use ssc_context::INSTRUCTIONS_HEADER;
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

const RULES: &str = "Interview rules: answer in the STAR format.";

/// A window whose n-th grab returns image bytes [0xFF, 0xD8, n] (so images can be told apart).
#[derive(Default)]
struct Window {
    grabs: Mutex<Vec<bool>>,
    n: AtomicUsize,
    no_image: bool,
}

impl ScreenSource for Window {
    fn snapshot(&self) -> Result<ScreenSnapshot> {
        Ok(ScreenSnapshot {
            app: "Notion".into(),
            window_title: "Interview prep".into(),
            nodes: vec![ScreenNode { role: "Text".into(), text: RULES.into(), bounds: None }],
            source: ScreenTextSource::Accessibility,
            captured_at_ms: 0,
        })
    }
    fn grab(&self, image: bool) -> Result<ScreenGrab> {
        self.grabs.lock().unwrap().push(image);
        let n = self.n.fetch_add(1, Ordering::SeqCst) as u8 + 1;
        let mut g = ScreenGrab::from_snapshot(self.snapshot()?, None);
        if image && self.no_image {
            g.image_error = Some("Screen Recording permission is off".into());
        } else if image {
            g.image = Some(PromptImage { mime: "image/jpeg".into(), data: vec![0xFF, 0xD8, n] });
            g.thumb = Some(vec![0xFF, 0xD8, n]);
        }
        Ok(g)
    }
}

const CUE: &str = "1. Situation first\n2. Then the task\n";
const SCREEN: &str = "Use the STAR format.\n";

struct Rig {
    pipeline: Pipeline,
    phone: PhoneMock,
    model: Arc<ScriptedAnswer>,
    window: Arc<Window>,
}

fn rig(mode: Mode, responses: &[&str], window: Window) -> Rig {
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
    let window = Arc::new(window);
    let parts = Parts {
        screen: Some(window.clone() as Arc<dyn ScreenSource>),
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
    Rig { pipeline: Pipeline::new(parts, Settings::new(Config { mode, ..Config::default() })), phone, model, window }
}

/// The next complete `instruction.list` (all parts of one rev).
async fn next_list(r: &mut Rig) -> InstructionList {
    let mut items = Vec::new();
    loop {
        let env = r.phone.wait_for("instruction.list", |m| matches!(m, Message::InstructionList(_))).await;
        let Message::InstructionList(l) = env.message else { unreachable!() };
        if l.part == 0 {
            items.clear();
        }
        items.extend(l.items.clone());
        if l.part + 1 == l.parts {
            return InstructionList { items, ..l };
        }
    }
}

/// Ask a typed question from the phone and return the prompt the model got.
async fn ask(r: &mut Rig, q: &str) -> ssc_core::types::Prompt {
    let before = r.model.prompts.lock().unwrap().len();
    r.phone.send(None, Command::Followup { answer_id: None, text: q.into() }).await;
    r.phone.wait_for("answer.end", |m| matches!(m, Message::AnswerEnd(_))).await;
    let prompts = r.model.prompts.lock().unwrap();
    assert_eq!(prompts.len(), before + 1);
    prompts[before].clone()
}

#[tokio::test(start_paused = true)]
async fn a_typed_instruction_is_on_at_once_and_reaches_every_answer_until_turned_off() {
    let mut r = rig(Mode::Cloud, &[CUE, CUE, CUE], Window::default());
    r.phone.send(None, Command::InstructionAdd { title: None, text: "Answer in Spanish.".into() }).await;
    let l = next_list(&mut r).await;
    assert_eq!(l.items.len(), 1);
    let item = l.items[0].clone();
    assert!(item.active && !item.has_image && l.notice.is_none());
    assert_eq!((item.kind, item.title.as_str()), (InstructionKind::Text, "Answer in Spanish."));

    let p = ask(&mut r, "How should I open?").await;
    assert!(p.prefix.contains(INSTRUCTIONS_HEADER), "{}", p.prefix);
    assert!(p.prefix.contains("- Answer in Spanish.: Answer in Spanish."));
    assert!(p.images.is_empty());

    // Edit while on: the next answer uses the new text.
    r.phone
        .send(
            None,
            Command::InstructionUpdate { id: item.id, title: "Language".into(), body: "Answer in French.".into() },
        )
        .await;
    let l = next_list(&mut r).await;
    assert!(l.items[0].active && l.items[0].title == "Language");
    let p = ask(&mut r, "How should I open?").await;
    assert!(p.prefix.contains("- Language: Answer in French.") && !p.prefix.contains("Spanish"));

    // Off: gone from the next answer, still saved.
    r.phone.send(None, Command::InstructionSetActive { id: item.id, active: false }).await;
    let l = next_list(&mut r).await;
    assert!(!l.items[0].active);
    let p = ask(&mut r, "How should I open?").await;
    assert!(!p.prefix.contains(INSTRUCTIONS_HEADER));
    assert_eq!(r.pipeline.instructions().await.unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_screen_instruction_is_saved_in_one_step_and_its_image_goes_before_the_screen() {
    let mut r = rig(Mode::Cloud, &[SCREEN], Window::default());
    r.phone.send(None, Command::InstructionScreen).await;
    let l = next_list(&mut r).await;
    let item = l.items[0].clone();
    assert_eq!(item.kind, InstructionKind::Screen);
    assert!(item.active && item.has_image);
    assert_eq!(item.title, "Notion — Interview prep");
    assert_eq!(item.body, RULES, "the window text is kept with it");
    assert_eq!(item.thumb.as_deref(), Some("data:image/jpeg;base64,/9gB"));

    // Answer a screen: the instruction screenshot (grab 1) first, the screen (grab 2) last.
    r.pipeline.answer_from_screen().unwrap();
    r.phone.wait_for("answer.end", |m| matches!(m, Message::AnswerEnd(_))).await;
    let p = r.model.prompts.lock().unwrap()[0].clone();
    let imgs: Vec<Vec<u8>> = p.images.iter().map(|i| i.data.clone()).collect();
    assert_eq!(imgs, [vec![0xFF, 0xD8, 1], vec![0xFF, 0xD8, 2]]);
    assert!(p.prefix.contains("- Notion — Interview prep (screenshot: attached image 1)"), "{}", p.prefix);
    assert!(p.prefix.contains("Images attached before the captures are the user's own instruction screenshots"));
    assert_eq!(*r.window.grabs.lock().unwrap(), vec![true, true]);
}

#[tokio::test(start_paused = true)]
async fn ending_the_session_turns_every_instruction_off_but_keeps_them() {
    let mut r = rig(Mode::Cloud, &[CUE], Window::default());
    r.pipeline.start_session(None).await.unwrap();
    let a = r.pipeline.add_instruction_text(Some("Tone".into()), "Be blunt.".into()).await.unwrap();
    let b = r.pipeline.add_instruction_from_screen().await.unwrap();
    assert!(r.pipeline.instructions().await.unwrap().iter().all(|(_, on)| *on));

    r.pipeline.end_session(SessionEndReason::User).await.unwrap();
    let l = loop {
        let l = next_list(&mut r).await;
        if l.items.iter().all(|i| !i.active) {
            break l;
        }
    };
    assert_eq!(l.items.iter().map(|i| i.id).collect::<Vec<_>>(), [b.id, a.id], "both kept, newest first");
    let p = ask(&mut r, "Next question?").await;
    assert!(!p.prefix.contains(INSTRUCTIONS_HEADER) && p.images.is_empty());

    // Reuse in the next session: pick it again.
    r.pipeline.set_instruction_active(b.id, true).await.unwrap();
    assert_eq!(r.pipeline.instructions().await.unwrap().iter().filter(|(_, on)| *on).count(), 1);
}

#[tokio::test(start_paused = true)]
async fn local_only_sends_screenshots_as_their_text() {
    let mut r = rig(Mode::Local, &[CUE], Window::default());
    let i = r.pipeline.add_instruction_from_screen().await.unwrap();
    assert!(!i.has_image, "local-only captures text only");
    assert_eq!(*r.window.grabs.lock().unwrap(), vec![false]);
    let p = ask(&mut r, "How should I answer?").await;
    assert!(p.images.is_empty());
    assert!(p.prefix.contains(&format!("- Notion — Interview prep (screenshot, its text): {RULES}")), "{}", p.prefix);
}

#[tokio::test(start_paused = true)]
async fn a_failed_capture_saves_nothing_and_tells_the_phone() {
    let mut r = rig(Mode::Cloud, &[], Window { no_image: true, ..Default::default() });
    r.phone.send(None, Command::InstructionScreen).await;
    let l = next_list(&mut r).await;
    assert!(l.items.is_empty());
    assert_eq!(l.notice.as_deref(), Some("Couldn't capture the screen: Screen Recording permission is off"));
    // Bad edits and deletes report too.
    r.phone.send(None, Command::InstructionDelete { id: uuid::Uuid::new_v4() }).await;
    assert_eq!(next_list(&mut r).await.notice.as_deref(), Some("That instruction no longer exists."));
}

#[tokio::test(start_paused = true)]
async fn deleting_an_active_instruction_stops_it_at_once() {
    let mut r = rig(Mode::Cloud, &[CUE], Window::default());
    let a = r.pipeline.add_instruction_text(None, "Answer in Spanish.".into()).await.unwrap();
    r.phone.send(None, Command::InstructionDelete { id: a.id }).await;
    loop {
        if next_list(&mut r).await.items.is_empty() {
            break;
        }
    }
    let p = ask(&mut r, "Hello?").await;
    assert!(!p.prefix.contains(INSTRUCTIONS_HEADER));
    // The phone can always ask for the list.
    r.phone.send(None, Command::InstructionList).await;
    assert!(next_list(&mut r).await.items.is_empty());
}

/// Commands run in parallel tasks: a delete racing an activation must never leave a deleted
/// instruction on (regression for the unserialised first version). The active set is only
/// visible in prompts, so the check is the next answer's prefix.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delete_racing_an_activation_never_leaves_a_deleted_instruction_on() {
    let mut r = rig(Mode::Cloud, &[CUE], Window::default());
    for _ in 0..40 {
        let i = r.pipeline.add_instruction_text(None, "Stale rule".into()).await.unwrap();
        r.pipeline.set_instruction_active(i.id, false).await.unwrap();
        let (p1, p2) = (r.pipeline.clone(), r.pipeline.clone());
        let on = tokio::spawn(async move { p1.set_instruction_active(i.id, true).await });
        let del = tokio::spawn(async move { p2.delete_instruction(i.id).await });
        let _ = on.await.unwrap(); // NotFound when the delete went first
        del.await.unwrap().unwrap();
    }
    assert!(r.pipeline.instructions().await.unwrap().is_empty());
    let p = ask(&mut r, "Anything on?").await;
    assert!(!p.prefix.contains(INSTRUCTIONS_HEADER), "a deleted instruction is still on:\n{}", p.prefix);
}
