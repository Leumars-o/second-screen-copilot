/** A model id from `answer.start.model` (`provider/model`, e.g. `groq/qwen/qwen3.8-27b`,
 * `ollama/gemma4:e2b`), split for display: the model's own name and who ran it. */
export interface ModelLabel {
  name: string;
  provider: string;
  local: boolean;
}

const PROVIDER: Record<string, string> = {
  groq: "Groq",
  gemini: "Gemini",
  anthropic: "Anthropic",
  openai: "OpenAI",
  ollama: "local",
};

export function modelLabel(id: string): ModelLabel {
  const slash = id.indexOf("/");
  if (slash <= 0) return { name: id, provider: "", local: false };
  const p = id.slice(0, slash);
  const rest = id.slice(slash + 1);
  // Groq ids carry the publisher too ("qwen/qwen3.8-27b"): the last part is the model.
  const name = rest.slice(rest.lastIndexOf("/") + 1) || rest;
  return { name, provider: PROVIDER[p] ?? p, local: p === "ollama" };
}

/** "qwen3.8-27b · Groq" */
export function modelText(id: string): string {
  const m = modelLabel(id);
  return m.provider ? `${m.name} · ${m.provider}` : m.name;
}
