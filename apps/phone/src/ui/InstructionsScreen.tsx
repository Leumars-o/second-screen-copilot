"use client";
import { useEffect, useState } from "react";
import type { Copilot, InstructionItem } from "../lib/copilot";

const KIND: Record<InstructionItem["kind"], string> = { text: "Typed", file: "File", screen: "Screenshot" };

interface Draft {
  id?: string;
  title: string;
  body: string;
}

/** CR-24: standing instructions. On ones apply to every answer until turned off or the session
 * ends; all stay listed until deleted, to be turned on again later. */
export function InstructionsScreen({
  copilot,
  items,
  notice,
  online,
}: {
  copilot: Copilot;
  items: InstructionItem[] | null;
  notice: string | null;
  online: boolean;
}) {
  const [draft, setDraft] = useState<Draft | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);
  /** The list (by identity) that was showing when "From PC screen" was tapped; null = idle. */
  const [capturing, setCapturing] = useState<InstructionItem[] | null | undefined>(undefined);

  useEffect(() => {
    if (online) void copilot.listInstructions();
  }, [copilot, online]);

  // The next list from the PC (success or a notice) ends the capture wait.
  useEffect(() => {
    if (capturing !== undefined && items !== capturing) setCapturing(undefined);
  }, [items, capturing]);

  const fromScreen = () => {
    setCapturing(items);
    void copilot.instructionFromScreen();
    setTimeout(() => setCapturing(undefined), 15_000);
  };

  const save = () => {
    if (!draft || !draft.body.trim()) return;
    if (draft.id) void copilot.updateInstruction(draft.id, draft.title, draft.body);
    else void copilot.addInstruction(draft.body, draft.title);
    setDraft(null);
  };

  const remove = (id: string) => {
    if (confirmDelete !== id) return setConfirmDelete(id);
    setConfirmDelete(null);
    void copilot.deleteInstruction(id);
  };

  if (draft) {
    return (
      <section className="screen" data-testid="instruction-edit">
        <h1>{draft.id ? "Edit instruction" : "New instruction"}</h1>
        <label className="field">
          <span>Title (optional)</span>
          <input value={draft.title} maxLength={200} onChange={(e) => setDraft({ ...draft, title: e.target.value })} data-testid="instruction-title" />
        </label>
        <label className="field">
          <span>Instruction</span>
          <textarea
            value={draft.body}
            rows={6}
            maxLength={8000}
            placeholder="e.g. Answer in Spanish. Keep every answer to two sentences."
            onChange={(e) => setDraft({ ...draft, body: e.target.value })}
            data-testid="instruction-body"
          />
        </label>
        <div className="row">
          <button type="button" className="primary" disabled={!draft.body.trim() || !online} onClick={save} data-testid="instruction-save">
            {draft.id ? "Save" : "Add and turn on"}
          </button>
          <button type="button" onClick={() => setDraft(null)}>
            Cancel
          </button>
        </div>
      </section>
    );
  }

  const on = (items ?? []).filter((i) => i.active).length;
  return (
    <section className="screen" data-testid="instructions-screen">
      <div className="row spread">
        <h1>Instructions</h1>
        <button type="button" disabled={!online} onClick={() => setDraft({ title: "", body: "" })} data-testid="instruction-new">
          New
        </button>
      </div>
      <p className="muted small">
        Instructions that are on apply to every answer until you turn them off or the session ends. They stay here so you can turn them on again.
      </p>
      <button
        type="button"
        className="primary read-screen"
        disabled={!online || capturing !== undefined}
        onClick={fromScreen}
        data-testid="instruction-from-screen"
      >
        {capturing !== undefined ? "Capturing the PC screen…" : "Add from PC screen"}
      </button>
      {notice && (
        <p className="notice" role="alert" data-testid="instruction-notice">
          {notice}
        </p>
      )}
      {items === null && <p className="muted">{online ? "Loading…" : "Connect to the PC to see instructions."}</p>}
      {items !== null && items.length === 0 && <p className="muted">No instructions yet.</p>}
      {items !== null && items.length > 0 && <p className="muted small" data-testid="instructions-on">{on === 0 ? "None on." : `${on} on.`}</p>}
      <ul className="memory-list">
        {(items ?? []).map((i) => (
          <li key={i.id} className={`memory-item instruction${i.active ? " on" : ""}`} data-testid="instruction-item">
            {i.thumb && <img className="instr-thumb" src={i.thumb} alt="Screenshot" />}
            <button
              type="button"
              className="memory-open"
              disabled={!online}
              onClick={() => setDraft({ id: i.id, title: i.title, body: i.body })}
              aria-label={`Edit ${i.title}`}
            >
              <span className="muted small">
                {KIND[i.kind]}
                {i.active ? " · on" : ""}
              </span>
              <strong>{i.title}</strong>
              {i.body && <span className="muted clamp">{i.body}</span>}
            </button>
            <div className="instr-actions">
              <button
                type="button"
                className={i.active ? "primary" : ""}
                aria-pressed={i.active}
                disabled={!online}
                onClick={() => void copilot.setInstructionActive(i.id, !i.active)}
                data-testid="instruction-toggle"
              >
                {i.active ? "On" : "Off"}
              </button>
              <button type="button" className={confirmDelete === i.id ? "danger" : ""} disabled={!online} onClick={() => remove(i.id)} data-testid="instruction-delete">
                {confirmDelete === i.id ? "Confirm" : "Delete"}
              </button>
            </div>
          </li>
        ))}
      </ul>
    </section>
  );
}
