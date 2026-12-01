"use client";
import { useEffect, useState } from "react";
import type { Copilot, StackItem } from "../lib/copilot";

/** CR-25: the multi-capture stack. Captures are added from here or with the PC hotkey (adjust the
 * PC screen between them: scroll, switch windows), then sent together with an optional question. */
export function StackTray({
  copilot,
  items,
  max,
  notice,
  online,
  text,
  onText,
  waiting,
  onSent,
}: {
  copilot: Copilot;
  items: StackItem[] | null;
  max: number;
  notice: string | null;
  online: boolean;
  /** The question draft (kept by the parent so it survives a tab switch). */
  text: string;
  onText: (t: string) => void;
  /** Sent, and the answer has not arrived yet. */
  waiting: boolean;
  onSent: () => void;
}) {
  const shots = items ?? [];
  /** The stack (by identity) that was showing when "Add" was tapped; undefined = idle. */
  const [adding, setAdding] = useState<StackItem[] | null | undefined>(undefined);

  // The next stack from the PC (success or a notice) ends the capture wait.
  useEffect(() => {
    if (adding !== undefined && items !== adding) setAdding(undefined);
  }, [items, adding]);

  const add = () => {
    setAdding(items);
    void copilot.stackAdd();
    // A capture that produces nothing (PC asleep) must not leave the button stuck.
    setTimeout(() => setAdding(undefined), 15_000);
  };

  const send = () => {
    void copilot.stackSend(text);
    onText("");
    onSent();
  };

  const full = shots.length >= max;
  return (
    <div className="stack" data-testid="stack">
      <button
        type="button"
        className="stack-add"
        disabled={!online || adding !== undefined || full}
        onClick={add}
        data-testid="stack-add"
      >
        {adding !== undefined ? "Capturing…" : shots.length ? `Add PC screen to stack (${shots.length}/${max})` : "Add PC screen to stack"}
      </button>
      {notice && (
        <p className="notice" data-testid="stack-notice">
          {notice}
        </p>
      )}
      {shots.length > 0 && (
        <div className="card stack-card" data-testid="stack-card">
          <p className="muted small">
            {shots.length} of {max} captures. Adjust the PC screen and add more, then send them together.
          </p>
          <ol className="stack-shots">
            {shots.map((s, k) => (
              <li key={s.id} data-testid="stack-shot">
                {s.thumb ? <img src={s.thumb} alt={`Capture ${k + 1}: ${s.title}`} /> : <span className="stack-nothumb">{k + 1}</span>}
                <span className="stack-title">{s.title}</span>
                <button type="button" className="small" onClick={() => void copilot.stackRemove(s.id)} aria-label={`Remove capture ${k + 1}`} data-testid="stack-remove">
                  Remove
                </button>
              </li>
            ))}
          </ol>
          <form
            onSubmit={(e) => {
              e.preventDefault();
              send();
            }}
          >
            <textarea
              value={text}
              rows={2}
              maxLength={2000}
              placeholder="Ask about these captures (optional)"
              onChange={(e) => onText(e.target.value)}
              data-testid="stack-text"
            />
            <div className="row">
              <button type="submit" className="primary" disabled={!online || waiting} data-testid="stack-send">
                {waiting ? "Answering…" : shots.length === 1 ? "Send 1 capture" : `Send ${shots.length} captures`}
              </button>
              <button type="button" onClick={() => void copilot.stackClear()} disabled={!online} data-testid="stack-clear">
                Clear
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
}
