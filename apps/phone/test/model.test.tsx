// Which model answered: the label helper, the card chip and the top indicator line.
import { act } from "react";
import { createRoot } from "react-dom/client";
import { describe, expect, it } from "vitest";
import type { AnyEnvelope } from "@ssc/protocol";
import { Copilot } from "../src/lib/copilot";
import { modelLabel, modelText } from "../src/lib/model";
import { AnswerCard } from "../src/ui/AnswerCard";
import { AnswerModelLine } from "../src/ui/App";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const AID = "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d";
const e = (type: AnyEnvelope["type"], payload: unknown, seq: number) => ({ v: 1, type, seq, ts: 1, session_id: null, payload }) as AnyEnvelope;
const start = (model: string) => ({ answer_id: AID, trigger: "screen", format: "screen", intent: "none", urgency: "high", model });
const end = (reason: "done" | "error") => ({ answer_id: AID, reason, cues: [], not_in_docs: false });

function mount(c: Copilot) {
  const host = document.createElement("div");
  const root = createRoot(host);
  act(() =>
    root.render(
      <>
        <AnswerModelLine answer={c.answer(AID)} />
        <AnswerCard copilot={c} answer={c.answer(AID)!} current />
      </>,
    ),
  );
  return host;
}
const text = (h: HTMLElement, id: string) => h.querySelector(`[data-testid="${id}"]`)?.textContent ?? null;

describe("model label", () => {
  it("splits the PC's provider/model ids", () => {
    expect(modelLabel("groq/qwen/qwen3.8-27b")).toEqual({ name: "qwen3.8-27b", provider: "Groq", local: false });
    expect(modelLabel("gemini/gemini-3.5-flash-lite")).toEqual({ name: "gemini-3.5-flash-lite", provider: "Gemini", local: false });
    expect(modelLabel("ollama/gemma4:e2b")).toEqual({ name: "gemma4:e2b", provider: "local", local: true });
    expect(modelLabel("anthropic/claude-opus-5-5").provider).toBe("Anthropic");
    expect(modelLabel("acme/m1")).toEqual({ name: "m1", provider: "acme", local: false });
    expect(modelText("mock")).toBe("mock");
    expect(modelText("ollama/gemma4:e2b")).toBe("gemma4:e2b · local");
  });

  it("shows the answering model at the top and on the card", () => {
    const c = new Copilot({ send: () => true, afterPaint: () => undefined });
    c.handle(e("answer.start", start("gemini/gemini-3.5-flash-lite"), 1));
    c.handle(e("answer.delta", { answer_id: AID, block: "cue", text: "Click Save." }, 2));
    let h = mount(c);
    expect(text(h, "answer-model")).toBe("Answering: gemini-3.5-flash-lite · Gemini");
    expect(text(h, "card-model")).toBe("gemini-3.5-flash-lite · Gemini");

    c.handle(e("answer.end", end("done"), 3));
    h = mount(c);
    expect(text(h, "answer-model")).toBe("Answered by gemini-3.5-flash-lite · Gemini");
  });

  it("a failed answer names no model (its id is only the one the PC meant to use)", () => {
    const c = new Copilot({ send: () => true, afterPaint: () => undefined });
    c.handle(e("answer.start", start("groq/qwen/qwen3.8-27b"), 1));
    c.handle(e("answer.end", end("error"), 2));
    const h = mount(c);
    expect(text(h, "answer-model")).toBe("Last answer failed: see Logs");
    expect(text(h, "card-model")).toBeNull();
  });

  it("no answer yet: no line", () => {
    const host = document.createElement("div");
    act(() => createRoot(host).render(<AnswerModelLine answer={undefined} />));
    expect(host.innerHTML).toBe("");
  });
});
