import { describe, expect, it } from "vitest";
import type { AgentStatus, AnyEnvelope, Command, Outgoing } from "@ssc/protocol";
import { isValidEnvelope } from "@ssc/protocol";
import { Copilot, MAX_LOGS } from "../src/lib/copilot";
import { STATUS_STALE_MS, healthLine } from "../src/ui/LogsScreen";
import { VIBRATION } from "../src/lib/vibrate";

const AID = "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d";
const SID = "3f2b8c1e-9a4d-4e7b-8c21-5d6f7a8b9c0d";
let seq = 0;
const env = (type: AnyEnvelope["type"], payload: unknown): AnyEnvelope => ({ v: 1, type, seq: ++seq, ts: 1, session_id: SID, payload }) as AnyEnvelope;

function setup() {
  const sent: Outgoing[] = [];
  const vibrations: number[][] = [];
  const paints: (() => void)[] = [];
  let t = 0;
  const c = new Copilot({
    send: (m) => (sent.push(m), true),
    vibrate: (p) => vibrations.push(p),
    now: () => t,
    afterPaint: (cb) => paints.push(cb),
  });
  return { c, sent, vibrations, paints, setTime: (v: number) => (t = v), commands: () => sent.map((s) => s.payload as Command) };
}

const start = (urgency = "high") => env("answer.start", { answer_id: AID, trigger: "question", format: "cue", intent: "technical", urgency, model: "m" });
const delta = (text: string, block = "cue") => env("answer.delta", { answer_id: AID, block, text });

describe("Copilot", () => {
  it("vibrates once on the first delta with the urgency pattern and reports delta_ms after paint", () => {
    const { c, vibrations, paints, setTime, commands } = setup();
    c.handle(start("medium"));
    expect(vibrations).toEqual([]); // not on answer.start
    setTime(100);
    c.handle(delta("1. Req"));
    c.handle(delta("uirements\n"));
    expect(vibrations).toEqual([VIBRATION.medium]);
    expect(paints).toHaveLength(1);
    setTime(112.4);
    paints[0]!();
    expect(commands()).toEqual([{ action: "feedback", answer_id: AID, item: { kind: "timing", stage: "phone_rendered", delta_ms: 12 } }]);
  });

  it("every outgoing command is a valid contract frame", () => {
    const { c, sent, paints } = setup();
    c.handle(start());
    c.handle(delta("x"));
    paints[0]!();
    c.pin(AID);
    c.pin(AID); // unpin: local only
    c.rate(AID, "up");
    c.simple("regenerate", AID);
    c.simple("shorter", AID);
    c.simple("number", AID);
    c.expandAll(AID);
    void c.followup("  what about SSO?  ", AID);
    void c.followup("   "); // empty: not sent
    c.listMemory();
    c.confirmContact("b1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d", true);
    expect(sent.map((s) => (s.payload as Command).action)).toEqual([
      "feedback", "pin", "feedback", "regenerate", "shorter", "number", "expand_all", "followup", "memory.list", "contact.confirm",
    ]);
    for (const [i, s] of sent.entries()) {
      expect(isValidEnvelope({ v: 1, type: s.type, seq: i + 1, ts: 1, session_id: SID, payload: s.payload }), JSON.stringify(s)).toBe(true);
    }
    expect((sent[7]!.payload as { text: string }).text).toBe("what about SSO?");
  });

  it("streams into the sink, keeps text for late mounts, and structures on answer.end", () => {
    const { c } = setup();
    c.handle(start());
    c.handle(delta("1. A\n"));
    const got: string[] = [];
    c.registerSink(AID, { append: (_b, t) => got.push(t) });
    c.handle(delta("2. B\n"));
    c.handle(delta("more", "detail"));
    expect(got).toEqual(["2. B\n", "more"]);
    expect(c.answer(AID)!.text).toEqual({ cue: "1. A\n2. B\n", detail: "more" });
    c.handle(env("answer.end", { answer_id: AID, reason: "done", cues: [{ text: "A", expand: "a" }, { text: "B" }], not_in_docs: false }));
    expect(c.answer(AID)!.end!.cues).toHaveLength(2);
  });

  it("tap-to-expand keeps one cue open at a time", () => {
    const { c } = setup();
    c.handle(start());
    c.toggleCue(AID, 0);
    expect(c.answer(AID)!.expanded).toBe(0);
    c.toggleCue(AID, 2);
    expect(c.answer(AID)!.expanded).toBe(2);
    c.toggleCue(AID, 2);
    expect(c.answer(AID)!.expanded).toBeNull();
  });

  it("ignores deltas and ends for unknown answers, and duplicate starts", () => {
    const { c, vibrations } = setup();
    c.handle(delta("x"));
    c.handle(env("answer.end", { answer_id: AID, reason: "done", cues: [], not_in_docs: true }));
    expect(c.getState().answers).toEqual([]);
    expect(vibrations).toEqual([]);
    c.handle(start());
    c.handle(start());
    expect(c.getState().answers).toHaveLength(1);
  });

  it("tracks session, summary, memory and transcript", () => {
    const { c } = setup();
    c.handle(env("session.start", { session_id: SID, profile_id: "p", mode: "local" }));
    expect(c.getState().session?.mode).toBe("local");
    c.handle(env("transcript.partial", { speaker: "them", text: "How", final: false, t0: 0, t1: 1 }));
    c.handle(env("transcript.partial", { speaker: "them", text: "How much?", final: true, t0: 0, t1: 2 }));
    expect(c.getState().transcript.map((t) => t.text)).toEqual(["How much?"]);
    c.handle(env("session.end", { session_id: SID, reason: "user" }));
    expect(c.getState().session).toBeNull();
    c.handle(env("session.summary", { session_id: SID, summary: "s", action_items: [], followup_email: "e", contact_suggestions: [] }));
    c.handle(env("session.summary", { session_id: SID, summary: "s2", action_items: [], followup_email: "e", contact_suggestions: [] }));
    expect(c.getState().summaries.map((s) => s.summary)).toEqual(["s2"]);
    c.handle(env("memory.snapshot", { items: [] }));
    expect(c.getState().memory).toEqual([]);
  });
});

describe("CR-23 agent status and logs", () => {
  const mk = () => new Copilot({ send: () => true, afterPaint: (cb) => cb() });
  const env = (type: string, payload: unknown) => ({ v: 1, type, seq: 1, ts: 0, session_id: null, payload }) as never;

  it("keeps each log line once across live lines and the sync backlog, oldest first, capped", () => {
    const c = mk();
    const a = { t: 2, level: "error", source: "ssc-pipeline", text: "screen hotkey: could not read" } as const;
    const b = { t: 1, level: "info", source: "ssc-agent", text: "agent started" } as const;
    c.handle(env("agent.log", { entries: [a] }));
    c.handle(env("agent.log", { entries: [b, a] })); // backlog overlaps
    expect(c.getState().logs.map((e) => e.t)).toEqual([1, 2]);
    c.handle(env("agent.log", { entries: Array.from({ length: MAX_LOGS + 10 }, (_, i) => ({ t: 10 + i, level: "info", source: "x", text: `l${i}` })) }));
    expect(c.getState().logs).toHaveLength(MAX_LOGS);
    expect(c.getState().logs.at(-1)!.text).toBe(`l${MAX_LOGS + 9}`);
  });

  it("stores the status with its arrival time", () => {
    const c = mk();
    const s = { health: "warn", summary: "Answer models: Groq only", checks: [], capturing: false, t: 5 };
    c.handle(env("agent.status", s));
    expect(c.getState().agentStatus).toEqual(s);
    expect(c.getState().agentStatusAt).toBeGreaterThan(0);
  });
});

describe("CR-23 health line", () => {
  const ok: AgentStatus = { health: "ok", summary: "All good · capture off · cloud", checks: [], capturing: false, t: 0 };
  it("says when the link is down, when status is missing, stale, or reports the PC's summary", () => {
    expect(healthLine(false, ok, 0, 0)).toEqual({ level: "off", text: "Not connected to the PC" });
    expect(healthLine(true, null, null, 0).level).toBe("warn");
    expect(healthLine(true, ok, 1000, 1000 + 50_000)).toEqual({ level: "error", text: "No word from the PC for 50 s: agent stopped or busy?" });
    expect(healthLine(true, ok, 1000, 1000 + STATUS_STALE_MS).level).toBe("ok"); // not yet stale
    expect(healthLine(true, ok, 1000, 2000)).toEqual({ level: "ok", text: "All good · capture off · cloud" });
    expect(healthLine(true, { ...ok, health: "error", summary: "Screen Recording: missing" }, 0, 10).level).toBe("error");
  });
});

describe("CR-24 instructions", () => {
  const I1 = "0b7c1f2e-3d4a-4b5c-8d6e-7f8091a2b3c4";
  const I2 = "1c8d2a3f-4e5b-4c6d-9e7f-8091a2b3c4d5";
  const item = (id: string, active: boolean, kind = "text") => ({
    id, kind, title: `t-${id.slice(0, 4)}`, body: "b", active, has_image: kind === "screen", created_at: 1, updated_at: 1,
  });
  const part = (rev: number, p: number, parts: number, items: unknown[], notice?: string) =>
    env("instruction.list", notice ? { rev, part: p, parts, items, notice } : { rev, part: p, parts, items });

  it("assembles a multi-part list, and a part of another rev starts over", () => {
    const { c } = setup();
    c.handle(part(7, 0, 2, [item(I1, true)], "Couldn't capture the screen: denied"));
    expect(c.getState().instructions).toBeNull(); // not complete yet
    c.handle(part(7, 1, 2, [item(I2, false, "screen")]));
    expect(c.getState().instructions!.map((i) => i.id)).toEqual([I1, I2]);
    expect(c.getState().instructionNotice).toBe("Couldn't capture the screen: denied");

    // An unfinished rev 8 is dropped when rev 9 starts; the shown list stays until 9 completes.
    c.handle(part(8, 0, 2, [item(I2, true)]));
    c.handle(part(9, 0, 1, [item(I1, false)]));
    expect(c.getState().instructions!.map((i) => [i.id, i.active])).toEqual([[I1, false]]);
    expect(c.getState().instructionNotice).toBeNull(); // cleared by a list without one
    c.handle(part(9, 0, 1, []));
    expect(c.getState().instructions).toEqual([]);
  });

  it("sends valid commands and toggles optimistically", () => {
    const { c, sent, commands } = setup();
    c.handle(part(1, 0, 1, [item(I1, false)]));
    void c.listInstructions();
    void c.addInstruction("  Answer in Spanish.  ");
    void c.addInstruction("Be blunt.", "Tone");
    void c.addInstruction("   "); // empty: not sent
    void c.instructionFromScreen();
    void c.setInstructionActive(I1, true);
    expect(c.getState().instructions![0]!.active).toBe(true);
    void c.updateInstruction(I1, "  ", "First line\nmore");
    void c.deleteInstruction(I1);
    expect(commands()).toEqual([
      { action: "instruction.list" },
      { action: "instruction.add", text: "Answer in Spanish." },
      { action: "instruction.add", title: "Tone", text: "Be blunt." },
      { action: "instruction.screen" },
      { action: "instruction.set_active", id: I1, active: true },
      { action: "instruction.update", id: I1, title: "First line", body: "First line\nmore" },
      { action: "instruction.delete", id: I1 },
    ]);
    for (const [i, s] of sent.entries()) {
      expect(isValidEnvelope({ v: 1, type: s.type, seq: i + 1, ts: 1, session_id: SID, payload: s.payload }), JSON.stringify(s)).toBe(true);
    }
  });
});

describe("CR-25 multi-capture stack", () => {
  const S1 = "2d9e3b4a-5f6c-4d7e-8f90-a1b2c3d4e5f6";
  const S2 = "3e0f4c5b-6a7d-4e8f-9a01-b2c3d4e5f6a7";
  const shot = (id: string) => ({ id, title: `Chrome — ${id.slice(0, 4)}`, thumb: "data:image/jpeg;base64,/9j/2Q==" });
  const part = (rev: number, p: number, parts: number, items: unknown[], notice?: string) =>
    env("screen.stack", notice ? { rev, part: p, parts, max: 6, items, notice } : { rev, part: p, parts, max: 6, items });

  it("assembles a multi-part stack and keeps the notice of its rev only", () => {
    const { c } = setup();
    expect(c.getState().stack).toBeNull();
    c.handle(part(3, 0, 2, [shot(S1)], "The stack is full (6 captures). Send it or remove one."));
    expect(c.getState().stack).toBeNull(); // not complete yet
    c.handle(part(3, 1, 2, [shot(S2)]));
    expect(c.getState().stack!.map((s) => s.id)).toEqual([S1, S2]);
    expect(c.getState().stackNotice).toMatch(/full/);
    expect(c.getState().stackMax).toBe(6);
    // An unfinished rev is dropped when the next one starts.
    c.handle(part(4, 0, 2, [shot(S1)]));
    c.handle(part(5, 0, 1, []));
    expect(c.getState().stack).toEqual([]);
    expect(c.getState().stackNotice).toBeNull();
  });

  it("sends valid commands; remove and clear are optimistic", () => {
    const { c, sent, commands } = setup();
    c.handle(part(1, 0, 1, [shot(S1), shot(S2)]));
    void c.listStack();
    void c.stackAdd();
    void c.stackRemove(S1);
    expect(c.getState().stack!.map((s) => s.id)).toEqual([S2]);
    void c.stackSend("  why does line 40 throw?  ");
    void c.stackSend("   "); // blank question: sent without text
    void c.stackClear();
    expect(c.getState().stack).toEqual([]);
    expect(commands()).toEqual([
      { action: "stack.list" },
      { action: "stack.add" },
      { action: "stack.remove", id: S1 },
      { action: "stack.send", text: "why does line 40 throw?" },
      { action: "stack.send" },
      { action: "stack.clear" },
    ]);
    for (const [i, s] of sent.entries()) {
      expect(isValidEnvelope({ v: 1, type: s.type, seq: i + 1, ts: 1, session_id: SID, payload: s.payload }), JSON.stringify(s)).toBe(true);
    }
  });
});
