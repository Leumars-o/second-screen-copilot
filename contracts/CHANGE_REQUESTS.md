# Change requests

Workers add entries here instead of editing `contracts/` or `crates/ssc-core/`. The lead reviews them between waves.

Format:

```
## CR-<n> — <title>
- From: <brief id>
- What: ...
- Why: ...
- Proposed diff: ...
- Status: open | accepted (contracts-v1.x) | rejected (reason) | deferred
```

## CR-1 — Receivers cannot know the frame AAD before decrypting
- From: W1-PHONE, W1-PIPE (filed independently, merged by lead)
- What: `aad = session_id || seq` binds two values that are only inside the ciphertext. Nothing in the wire header (`0x01 || nonce || ct`) gives them. The receiver can guess `seq = last + 1`, but it cannot guess a *new* `session_id`: the `session.start` fixture's envelope already carries the new id.
- Why: Without a defined way to recover the AAD, the PC and phone may each pick a different workaround and stop interoperating.
- Workaround in TS (`packages/protocol-ts/src/crypto.ts` `openFrame`, marked `CR-1`): compute the unauthenticated candidate plaintext (`ct_body XOR XChaCha20 keystream from block 1`), read `session_id` and `seq` from it, then run the full AEAD decrypt with that AAD. Nothing is trusted unless the tag verifies. This works with the frozen vectors and with any sender that follows the README. In Rust, `chacha20::XChaCha20` seeked to byte 64 does the same.
- Proposed diff (pick one): (a) add the paragraph above to `contracts/crypto/README.md` as the normative receive algorithm (no wire change, vectors stay valid); or (b) v2 frame `0x02 || seq u64 BE || sid_len u8 || sid || nonce || ct`, which needs new vectors. Recommendation: (a).
- Decision / Rust impl (W1-PIPE) (lead, option a, no wire change, vectors unchanged): check that the first byte is `0x01`. Decrypt the body with the XChaCha20 keystream from block 1 (`chacha20::XChaCha20` seeked to byte 64; libsodium `crypto_stream_xchacha20_xor_ic(ic = 1)`) without checking the tag. Read only `session_id` and `seq` from that candidate plaintext, then run the full AEAD open with that AAD. Trust and parse nothing unless the tag verifies; the authenticated `seq`/`session_id` must equal the AAD values. Drop the frame on any failure. Implemented in `ssc-crypto::frame::open` (`// CR-1`).
- Status: accepted (contracts-v1.1), option (a): normative receive algorithm in contracts/crypto/README.md

## CR-2 — Transport framing of the plaintext pair.hello and pairing confirmation
- From: W1-PHONE, W1-PIPE (filed independently, merged by lead)
- What: The README does not say how the single plaintext frame is carried, or how the phone learns that pairing succeeded.
- Phone behaviour (CR-2 comments in `client.ts`): `pair.hello` is sent as a WebSocket **text** message (UTF-8 envelope JSON). Every encrypted frame is a **binary** message. The phone treats the first authentic encrypted frame from the PC (the mock sends a `heartbeat`) as pairing confirmation. The PC closes the socket on a failed proof.
- Proposed diff: add those three sentences to `contracts/crypto/README.md` § Pairing.
- Decision / Rust impl (W1-PIPE) (lead): `pair.hello` is a binary frame `0x00 || envelope JSON (UTF-8)` on the LAN and the relay alike. Every other frame is binary `0x01 || nonce || ct`, and text frames are ignored. Pairing is confirmed by the first authentic encrypted frame from the PC (a `heartbeat`). On a bad proof or an expired token, the PC closes the socket. On the relay, the socket belongs to the PC, so it stays open and the frame is dropped. Also implemented: a `heartbeat` without `echo` is answered at once with `echo = its ts` (RTT = now − echo), and the PC sends on the socket that last delivered a valid phone frame, falling back to the relay socket if there is none.
- Status: accepted (contracts-v1.1) as amended: binary 0x00 framing (`0x00 || envelope JSON`), per CR-R1

## CR-3 — Scope of `seq` across reconnects
- From: W1-PHONE, W1-PIPE (filed independently, merged by lead)
- What: The contract does not say whether `seq` (and the receiver's last-accepted value) resets on a new WebSocket connection or a LAN↔relay switch.
- Phone behaviour: seq state is per pairing. It is persisted in localStorage and keeps increasing across reconnects and reloads, so the relay cannot replay frames from an earlier connection. If the PC resets its counter on reconnect, the phone drops every frame as a replay.
- Proposed diff: README § Frames: "`seq` is scoped to the pairing (the key pair), not to a connection. Both sides persist next-send and last-accepted values across reconnects and restarts."
- Decision / Rust impl (W1-PIPE) (lead): `seq` is per pairing, not per connection. Persisted per pairing: `Counters { next_send, last_recv }`. `next_send` is a reservation: on start the sender reserves `[next_send, next_send + 1000)` and persists the new upper bound before sending; crossing a block reserves the next block and persists it again. `last_recv` is the replay window (the PC persists it at most once a second, and on clean shutdown through `device_snapshot`). Implemented in `ssc-crypto::frame::SecureChannel` (`SEQ_RESERVE_BLOCK = 1000`, `take_persist`). `PcTransport::take_device_updates` emits the records to write to the keychain (`// CR-3`).
- Status: accepted (contracts-v1.1)

## CR-4 — LAN `ws://` from an HTTPS-hosted PWA is blocked as mixed content
- From: W1-PHONE
- What: A PWA served over HTTPS (needed for the service worker, the camera and WebCrypto) cannot open `ws://<lan-ip>` URLs. Browsers block it as mixed content, and Chrome's Private Network Access rules add more limits. If the PWA is served over plain http from the PC instead, it loses the camera, WebCrypto and the service worker. The QR's first URL is therefore unusable in the hosted case, and the phone falls back to the relay.
- Why: "LAN first" will silently become "relay always" on real phones.
- Options: (a) the PC serves the PWA over HTTPS on the LAN with a cert the phone trusts (hard on phones); (b) accept relay-only for the hosted PWA and keep LAN for a wrapped/native shell later; (c) add `wss://` LAN with a public DNS name pointing at the LAN IP plus a real cert (the plex.direct pattern). The lead should decide; nothing in the phone code changes for (b) or (c).
- Status: accepted (user, 2026-11-17): option (c), LAN `wss://` on the user's Cloudflare sub-domain (DNS-only A record → LAN IP, Let's Encrypt via DNS-01). Implemented in Wave 2; see Build Sheet §10 item 7.

## CR-5 — Router settings missing from `Config`
- From: W1-MODELS
- What: add to `ssc_core::config::Models`: `gemini_tier: "paid" | "free"` (default `paid`), `strong_base_url: Option<String>`; add `testing: bool` (default false) and `redact_emails: bool` (default false) to `Config`.
- Why: the Gemini free-tier gate ("free tier only when `testing`"), optional email redaction and non-standard strong-model providers need user-visible settings. Today they live in `ssc_router::RouterOptions` (defaults: paid, testing off, emails off), so the settings UI can't persist them.
- Proposed diff: the four fields above with `#[serde(default)]`; `ssc_router::factory::build` then reads them from `Config` instead of `RouterOptions`.
- Status: accepted (contracts-v1.2). `GeminiTier` now lives in `ssc_core::config` (re-exported by `ssc-router`); `RouterOptions` keeps only internal timings and base URLs.

## CR-R1 — Wire framing of the unencrypted `pair.hello` (relay drops it today)
- From: W1-RELAY
- What: `contracts/crypto/README.md` says `pair.hello` is sent unencrypted, but not how it is framed on the WebSocket. The relay (per its brief) forwards only binary frames whose first byte is `0x01` and drops text frames, so a `pair.hello` sent through the relay as a text/JSON frame is silently dropped. Pairing therefore only works on the LAN unless the framing is pinned down.
- Why: the QR payload lists a `wss://relay…/r/<room_id>` URL, so a phone that is off the PC's network at pairing time would try to pair through the relay and hang.
- Proposed diff (pick one):
  1. `contracts/crypto/README.md`: "`pair.hello` is sent as a binary frame `0x00 || envelope JSON (UTF-8)`; every other frame uses version `0x01`." The relay then also forwards version `0x00` frames (same 64 KB / rate limits). Small relay change, owned by W1-RELAY.
  2. Or state explicitly that pairing is LAN-only and the relay URL in the QR is for later sessions only.
- Status: accepted (contracts-v1.1)

## CR-6 — Config and keychain entries for the CR-4 domain transport
- From: lead
- What: `Config.lan_domain: Option<String>` (the DNS-only host, e.g. `relay.live-preview.space`); `SecretKey::Cloudflare` (`api.cloudflare`, Zone→DNS→Edit token), `SecretKey::AcmeAccount` (`device.acme_account`), `SecretKey::LanTlsKey` (`device.lan_tls_key`).
- Why: W2-INTEGRATE needs somewhere to read the domain and keep the ACME account key and certificate private key out of plain files.
- Status: accepted (contracts-v1.2)

## CR-7 — Correct Jev defaults
- From: lead (live call, 2026-11-17)
- What: `models.decision_cloud_base_url` default `https://api.typesafe.ai`; `models.decision_cloud_model` default `jev-1.14.0` (the API rejects `jev-1.14` with `Unknown model`; `jev-latest` resolves to `jev-1.14.0`). Live response matched the documented shape: `{model, answers: {id: {type:"noul", noul} | {type:"choice", choice, confidence, probabilities}}, usage}`; 0.56 s round trip.
- Status: accepted (contracts-v1.3)

## CR-8 — Default strong model `anthropic/claude-opus-5-5`
- From: W2-ROUTER
- What: `models.strong_model` default `Some("anthropic/claude-opus-5-5")` instead of `None`; update the doc comment ("Sonnet-class model … None = disabled") to "strong tier model, provider/model; None = disabled".
- Why: Build Sheet §10 item 8 and the user rule "best available model everywhere" name Claude Opus 5.5 (native Messages adapter, adaptive thinking, `effort: low`) as the strong model. With `None` the strong tier and the cloud post-call model are off until the user types a model id. The default is safe without a key: `factory::build_strong` returns no strong tier when `api.strong` is missing, and local-only mode never reads it.
- Proposed diff: `strong_model: Some("anthropic/claude-opus-5-5".into()),` in `impl Default for Models`; `ssc_router::providers::anthropic::DEFAULT_CLAUDE_MODEL` already holds the id. Adjust any ssc-core test that asserts `strong_model.is_none()`.
- Status: accepted (contracts-v1.4)

## CR-9 — Optional Cloudflare zone id for the CR-4 LAN domain
- From: W2-LANTLS
- What: add `Config.lan_zone_id: Option<String>` (`#[serde(default)]`), the Cloudflare zone id of `lan_domain`'s zone.
- Why: the A-record/ACME code finds the zone with `GET /zones?name=…`, which needs Zone→Zone→Read. A token scoped to Zone→DNS→Edit only cannot list zones, so the user must be able to give the zone id instead.
- Proposed diff: the field above; `ssc_transport::lan_tls::LanTlsOptions::zone_id` is then filled from it. Until then the stub (`// CR-9`) reads `$SSC_CLOUDFLARE_ZONE_ID`.
- Status: accepted (contracts-v1.4); the transport should read `cfg.lan_zone_id` and keep `SSC_CLOUDFLARE_ZONE_ID` only as an override.

## CR-10 — Jev/TypeSafe adapter copies the provider's error message into its error
- From: W2-HARDEN. Severity: **low**. Owner: W1-MODELS (`crates/ssc-router`).
- What: `crates/ssc-router/src/decision/mod.rs:75` wraps every non-2xx in `with_detail` (`:90`), which appends the body's `detail.message` / `error.message` (160 chars) to the `SscError`. A provider that echoes the key ("Incorrect API key provided: sk-…") or the request text puts it in the error string; with redaction off, the question is unredacted.
- Why it matters: error strings are logged and shown in the settings UI. Today `ssc-trigger` discards decision errors, so nothing leaks yet; the next `log(e)` would.
- Failing test: `crates/ssc-router/tests/security_router.rs::decision_adapter_errors_never_contain_the_key` (`#[ignore = "CR-10"]`).
- Proposed fix: keep only the sanitised `error_type`/`code` (as `http::map_status` already does), or scrub the message: drop it unless it matches a short allowlist (`Unknown model: <id>`), and never include it for 401/403.
- Status: fixed (W2-FIX-RUST, 8ace8bc) — message dropped for 401/403; otherwise the key (whole, or any word sharing its first/last 8 chars) is replaced by `[redacted]`, the rest kept.

## CR-11 — Replay window persisted at most once a second: replays accepted after a crash
- From: W2-HARDEN. Severity: **low**. Owner: W1-PIPE (`crates/ssc-transport`).
- What: `crates/ssc-transport/src/core.rs:412` (`maybe_persist`) hands the device record (with `last_recv`) to the keychain writer only when a seq block is reserved or ≥1 s after the last write (`:419`), while frames are delivered at once (`:325`). After a crash/kill, the PC restarts with a stale window and accepts again any phone frame recorded in that last second (e.g. a relay operator replaying `memory.delete` / `contact.confirm`).
- Failing test: `crates/ssc-transport/tests/security_link.rs::replay_window_is_persisted_before_frames_are_delivered` (`#[ignore = "CR-11"]`).
- Proposed fix: before delivering any non-heartbeat frame, persist `last_recv` (commands are rare, so one keychain write per command is cheap), or reserve the receive window like the send side: persist `last_recv + W` and, after a restart, drop frames below the persisted mark until the peer's seq passes it.
- Status: fixed (W2-FIX-RUST, 8ace8bc) — the advanced `last_recv` is handed to the keychain writer before each non-heartbeat frame is delivered (no receive-side reservation: that would drop legitimate phone frames after a restart). Residual: the keychain write itself is async, so a crash within that write (ms) can still lose it. Loopback command round trip p50 ≈ 0.70 ms before and after.

## CR-12 — LAN socket slots: no auth deadline and no Origin check
- From: W2-HARDEN. Severity: **medium** (availability only; the relay path still works). Owner: W1-PIPE (`crates/ssc-transport`).
- What: `crates/ssc-transport/src/ws.rs:19,82` allow 8 sockets; an unauthenticated socket is only closed after `dead_after` (15 s, `core.rs:340`) or 8 bad frames. `ws.rs:105,114` accept the upgrade from any `Origin`. WebSockets are not subject to CORS, so any web page open in a browser on the PC or the Wi-Fi (no LAN foothold needed) can keep all 8 slots busy and lock the paired phone out of the LAN path.
- Failing tests: `crates/ssc-transport/tests/security_link.rs::idle_unauthenticated_sockets_cannot_lock_out_the_phone`, `::cross_origin_browser_upgrades_are_refused` (both `#[ignore = "CR-12"]`).
- Proposed fix: (1) in the upgrade callback, refuse any `Origin` other than the PWA's origin (configurable; a native client sends none); (2) give unauthenticated sockets a short deadline (≈3 s to the first valid frame or `pair.hello`) and, when slots are full, evict the oldest unauthenticated socket instead of refusing the newcomer.
- Status: fixed (W2-FIX-RUST, 8ace8bc) — `TransportConfig::auth_deadline` (3 s) closes unauthenticated LAN sockets, LAN handshake uses the same budget; when the 8 slots are full a newcomer evicts the oldest unauthenticated socket (never an authenticated one); a browser `Origin` must match `TransportConfig::allowed_origins` (no `Origin` = native client, allowed). The PWA origin is not in `Config`, so `from_core` derives it: `https://<parent of lan_domain>` and its subdomains, `https://<relay host>` exactly, plus `$SSC_PWA_ORIGINS`. A PWA hosted elsewhere needs that env var (or a future Config field, CR).

## CR-13 — Cloudflare client takes over A records it did not create (incl. the zone apex)
- From: W2-HARDEN. Severity: **medium**. Owner: W2-LANTLS / W1-PIPE (`crates/ssc-transport/src/lan_tls`).
- What: `crates/ssc-transport/src/lan_tls/cloudflare.rs:149` (`upsert_a`) re-points any single existing `A` record with the configured name (`:160`). `normalize_domain` (`lan_tls/mod.rs:154`) accepts the bare zone. A typo in `lan_domain`, or setting it to `example.com` / `www.example.com`, silently points the user's website at a private LAN IP.
- Failing test: `crates/ssc-transport/tests/security_link.rs::refuses_to_repoint_records_it_does_not_own` (`#[ignore = "CR-13"]`; covers the apex and a foreign record).
- Proposed fix: mark records the agent creates (Cloudflare record `comment`, e.g. `managed-by: second-screen-copilot <pc-id>`) and update only records carrying that marker; refuse (touch nothing, clear error) when an unmarked record exists. Refuse a `lan_domain` equal to the zone name. The existing `proxied_record_is_switched_to_dns_only` test then needs a marked record.
- Status: fixed (W2-FIX-RUST, 8ace8bc) — records we create carry `comment: managed-by: second-screen-copilot`; only marked A records are updated; an unmarked record is adopted only if DNS-only and already pointing at the PC's LAN IP (marker added on the same update, existing note kept after it); otherwise refused untouched with "record exists and isn't managed by Second Screen Copilot". `lan_domain` equal to the zone (name from the zone lookup; two-label names when the token lacks Zone:Read) is refused.

## CR-14 — Local-only mode still calls the Cloudflare API and Let's Encrypt
- From: W2-HARDEN. Severity: **low** (metadata, not call content). Owner: W2-INTEGRATE (`crates/ssc-pipeline/src/transport.rs`) or W1-PIPE.
- What: `crates/ssc-pipeline/src/transport.rs:95` always spawns `LanTlsManager`, which (`lan_tls/mod.rs:200` onward) reads the Cloudflare token, publishes the LAN IP in the A record and orders certificates even when `mode = local`. The spec promises that in local mode "nothing leaves the PC except encrypted frames to the phone".
- Failing test: `crates/ssc-transport/tests/security_link.rs::local_only_mode_makes_no_cloudflare_or_acme_calls` (`#[ignore = "CR-14"]`).
- Proposed fix: in local-only mode, serve a still-valid cached certificate but make no Cloudflare/ACME call (manager checks `cfg.mode`); offer an explicit settings toggle "allow DNS/certificate upkeep in local-only mode" and show the consequence (plain `ws://` LAN is blocked by the HTTPS PWA, so the phone would use the relay) in the settings UI.
- Status: fixed (W2-FIX-RUST, 8ace8bc) — in local-only mode `ensure_lan_tls_with` makes no Cloudflare/ACME call (serves a still-valid cached certificate, else plain `ws://`) and `LanTlsManager` does one offline pass and stops. The suggested "allow upkeep in local-only mode" toggle needs a Config field (ssc-core frozen) and is not done.

## CR-15 — PWA has no Content-Security-Policy while holding the direction keys in localStorage
- From: W2-HARDEN. Severity: **low** (defence in depth; no injection sink found). Owner: W1-PHONE (`apps/phone`).
- What: `apps/phone/src/lib/connection.ts:1,40` keep the pairing (both direction keys) in `localStorage`; `apps/phone/next.config.ts` (static export) and `app/layout.tsx` set no CSP, so any script that ever runs on the PWA origin (a compromised dependency, a future HTML sink) can read the keys and decrypt or forge frames.
- Failing test: none (outside HARDEN's test paths); checked by reading the files.
- Proposed fix: add `<meta http-equiv="Content-Security-Policy" content="default-src 'self'; connect-src 'self' wss: ws:; script-src 'self'; object-src 'none'; base-uri 'none'">` (plus the hashes Next needs for its inline bootstrap) and a Playwright check that it is present; consider storing the keys as non-extractable WebCrypto keys in IndexedDB.
- Status: fixed (W2-FIX-PHONE, 76b1e36). Pairing sealed in IndexedDB under a non-extractable AES-GCM key (legacy localStorage migrated + deleted); per-page CSP meta with inline-script hashes + `out/_headers` (frame-ancestors etc.); Ajv validators precompiled so no `unsafe-eval` (only `'wasm-unsafe-eval'` for libsodium). connect-src is `'self' wss:` by default, narrow with `SSC_CSP_CONNECT` at build time. A script running live on the origin can still use the key handle; the CSP is the defence there.

## CR-16 — `pair.hello` "Sent once" and heartbeat `echo` descriptions (number provisional; lead may renumber)
- From: W3-FIX-LINK. Severity: **low** (descriptions only; no schema change). Owner: lead (`contracts/protocol/messages`).
- What: `pair.hello.schema.json` says the hello is "Sent once". Per the Wave 3 review (L4) the phone now resends it once per connection until the PC's first authentic frame confirms pairing (bounded to 8 connections), and the PC ignores a repeat of the hello its current pairing came from (same `phone_pub`). `heartbeat.schema.json` says `echo` is "the ts of the peer heartbeat being answered"; per H1 a side echoes only probes (heartbeats without `echo`), immediately; periodic heartbeats never carry `echo`, and the PC uses an echo for RTT only if it equals the ts of a probe it sent.
- Proposed fix: at the next contracts tag, reword pair.hello to "Sent unencrypted during pairing; repeated at most once per connection until the PC confirms; repeats are ignored." and heartbeat `echo` to "the ts of the peer's probe (a heartbeat without echo), set only on the immediate reply to it".
- Status: implemented in code (W3-FIX-LINK); descriptions pending.

## CR-17 — `{{known}}` slot for contact/account cards; "ask about past calls" (number provisional; lead may renumber)
- From: W3-FIX-PIPE. Severity: **low** (spec gap M7). Owner: lead (`contracts/prompts`).
- What: the spec's memory table uses contacts/accounts "when a known name or company appears on screen or in audio". `ssc-context` now matches saved contacts/accounts in the question, screen diff and recent transcript (`ssc_context::mentioned`, deterministic) and adds up to 3 compact cards within `Budget::known` (cloud 150 / local 40 tokens). The frozen `cue/fact/objection.v1.md` have no slot for them, so the cards ride at the top of `{{docs}}` under "Known people and companies (the user's saved notes):", with `<untrusted>` tags in notes neutralised.
- Proposed fix: at the next prompt version add `Known people and companies:\n{{known}}` before `Documents:` in cue/fact/objection (outside `<untrusted>`; notes are user-confirmed), and a rule line "Use these notes only for who someone is; never as product facts." Then `ssc-context` fills `{{known}}` instead of `{{docs}}`.
- "Ask about past calls" (spec: session history used for "search and ask about past calls"): not built. Short design: a phone `followup` whose text is about a past call ("what did Globex ask last week?") is answered from session history: `ssc-memory` already stores summary, action items and key Q&A per session; add a `search_sessions(query, k)` (same embedder, over summary + key Q&A) and a `{{history}}` slot (or a `history.v1.md` prompt) filled with the top 2–3 sessions' summaries, used when the follow-up mentions a known contact/account or a time phrase. Needs a prompt contract + a memory API, so it waits for the lead.
- Status: cards implemented in `{{docs}}` (W3-FIX-PIPE); slot and past-call answers pending.

## CR-18 — Default answer models from live measurements
- From: lead (live runs on the M1 Pro, 2026-11-18)
- What: `models.groq_model` default `qwen/qwen3.8-27b` (was `openai/gpt-oss-120b`); `models.gemini_model` default `gemini-3.5-flash-lite` (was `gemini-2.5-flash-lite`).
- Why: Groq TTFT p50/p95 ms: qwen3.8-27b 149/189 uncached, 325/2098 cached-prefix; gpt-oss-20b 454/478, 475/821; gpt-oss-120b 696/718, 698/1016. Cue rule checks (10 synthetic answers, all rules): qwen 7/10, gpt-oss-20b 6/10, gpt-oss-120b 6/10. Groq limits for this key are the same for all three (1,000 req/day, 8,000 tokens/min). `gemini-2.5-flash-lite` returns 404 on the OpenAI-compatible endpoint; `gemini-3.5-flash-lite` TTFT p50 1141 / p95 1906 ms (reasoning_effort low).
- Status: accepted (contracts-v1.5)

## CR-19 — QR as a link to the phone app (camera scan pairs in one step)
- From: lead (first real-phone pairing, 2026-11-18): the iPhone camera showed the raw JSON QR as text and offered to call the `exp` number.
- What: new `Config::pwa_url: Option<String>` (`https://…`, or `http://localhost` / `127.0.0.1` for development; no `#`). When set, the QR text is `<pwa_url>#pair=<base64url(JSON), no padding>`; the JSON is unchanged and still validated against `qr.schema.json`. When unset, the QR is the raw JSON as before. The phone accepts both forms from the in-app scanner and the paste box, and on load takes `#pair=` from the address bar (stripping it from history) and pairs, replacing any stored pairing.
- Why: the fragment is never sent to the server, so the token and `pc_pub` stay between the two devices, as with the raw form. A QR is a one-time, 120 s code either way.
- Status: accepted (contracts-v1.6). Implemented: `ssc_crypto::qr::{qr_text, check_pwa_url}`, `apps/phone/src/lib/connection.ts` (`qrJsonFromText`, `takePairFromLocation`), e2e "CR-19".

## CR-20 — Screen hotkey: grab the focused window, answer it with a vision model
- From: lead (first demo, 2026-11-18): ⌘⇧A on a question typed in Word answered from the profile docs instead. The hotkey only takes spoken questions, and the screen context was only the last screen *diff*, so a typed or on-screen question never reached the model. Continuous screen reading is also the least useful default.
- What:
  - `hotkeys.screen_answer` (default `Alt+Shift+S`, ⌥⇧S; ⌘⇧S is "Save As" in most Mac apps) and a tray item "Answer from screen" → `Pipeline::answer_from_screen`. Works with or without a session.
  - Capture: the **focused window** (lead's choice), ScreenCaptureKit, colour, scaled to ≤1600 px, JPEG q82 (`ssc_screen::grab`), plus the window's accessibility text. Local-only mode captures no image: text with the OCR fallback, answered by the local model.
  - `Prompt.images` (`PromptImage`): OpenAI-compatible `image_url` data URLs (Groq, Gemini), Anthropic base64 image blocks, Ollama `images`. Rate budget counts ~1.6k tokens per image.
  - **Redaction does not apply to the image** (lead's choice: raw image). Text redaction still runs on the prompt text.
  - New prompt `contracts/prompts/screen.v1.md` (answer line, `---`, up to 5 `N:` working lines; general knowledge allowed, user's product facts from docs only). New answer format `screen` in `answer.start` (protocol), shown on the phone as a free-text card. "Again" / "shorter" / "number" reuse the same grab (last 8 kept).
  - `Config::screen_watch` (default **false**): continuous screen reading and big-screen-change triggers are now opt-in.
- Fix found on the way: the trigger loop exited as soon as all input senders dropped, discarding a question still in its silence window; it was hidden by the screen loop always holding a sender. The loop now drains pending deadlines first (regression test `run_loop_still_fires_a_pending_question_after_inputs_close`).
- Model choice from live measurement (`crates/ssc-router/tests/screen_eval.rs`, 8 synthetic screens: diagram, typed general question, maths, multiple choice, bar chart, code, no question, product price without docs): Groq `qwen/qwen3.8-27b` 8/8, first token 0.5–1.8 s on real questions (11.8 s on the "no question" screen); Gemini 3.5 Flash-Lite 8/8, 1.5–10 s. Qwen accepts images, so the existing fast chain (Groq → Gemini) is the vision chain; Groq's 8k tokens/min limit allows a screenshot every ~20 s before the router falls back to Gemini.
- Status: accepted (contracts-v1.7).

## CR-20a — Prompts v2: answer the question, don't describe the screen
- From: lead (first real screen-hotkey run, 2026-11-18): on a WPS document holding "What is inference in AI?", the card's answer line repeated the question and three of five working lines described the screenshot ("The image shows a question prompt in a WPS Office document").
- What: `screen.v2.md` (was v1). It forbids restating the question and describing the screen, window, app or image, says the working lines must add substance, makes clear that profile and documents shape the answer and never replace it, says never to guess about the user's product, includes one worked example, and ends the dynamic part with "Now answer the question on the screen". `cue.v2.md` (was v1) adds the same general-knowledge rule and fixes the ambiguous `"N: text"` support-line format (models printed a literal `N:`); lines are now numbered like their cue.
- Eval (`screen_eval.rs`), now with a realistic About Me, profile and docs, a WPS-like window with toolbar text in the window-text slot, and graders for meta talk and an echoed question: Groq Qwen 9/9; Gemini 8/9 before the product-rule fix (its miss was an invented pricing hedge; the rule now says "never guess"). The live cue check on Qwen numbers its support lines correctly.
- Also: `SSC_DEBUG_ANSWERS=1` prints each answer's prompt text, model and raw output to the agent terminal (never to disk; the security test forbids storing screen content). The phone hides "Expand all" on screen cards.
- Status: accepted (contracts-v1.8).

## CR-21 — "Read PC screen" from the phone; screen answers without numbered points
- From: lead (2026-11-18, screen hotkey confirmed working): the numbered working lines under a screen answer were sometimes padding ("bogus"); and the screen read should be triggerable from the phone.
- What:
  - Protocol: command `{"action": "screen"}` (no answer id) → `Pipeline::answer_from_screen`, exactly the ⌥⇧S path. Fixtures `command.screen.json` (valid) and `command.screen.extra_field.json` (invalid).
  - Phone: a full-width "Read PC screen" button at the top of the Live screen, enabled while connected; it shows "Reading the screen…" until the new card lands (15 s cap).
  - `screen.v3.md` (was v2): after the answer, at most one or two plain sentences (max 40 words) of context, only when they genuinely help. No numbered points, bullets or lists, and never pad.
- Eval: Qwen 9/9 on v3; the grader now also fails numbered or bulleted lines after `---`.
- Status: accepted (contracts-v1.9).

## CR-22 — Screen grab without depending on Accessibility focus
- From: lead (2026-11-19): ⌥⇧S and "Read PC screen" failed with "could not read the focused window: unavailable: no focused application".
- Cause: the grab asked Accessibility for the focused app with a 50 ms per-message timeout (the poll loop's walk budget, applied to every AX message), and threw away the AXError. A live run on this Mac also showed Accessibility naming `UserNotificationCenter` (a system alert holding key focus) as the focused app, so the grab would capture the alert.
- Fix (`ssc-screen`): the per-message AX timeout is at least 250 ms (the walk enforces its own budget), and a hotkey grab walks with a 1 s budget. AX errors carry their code and name. When Accessibility fails, has no bounds, or names a system overlay or the agent itself (`NOT_A_GRAB_TARGET`), the grab uses the window server's frontmost layer-0 window (`CGWindowListCopyWindowInfo`, no Accessibility needed): app, title and bounds, then the image (and OCR in local mode).
- Verified live (release build): the window-server lookup takes under 1 ms, capture 60–110 ms, JPEG 9 ms, about 90 ms for the whole grab; it captured the real front window while AX named the notification center.
- Status: fixed.

## CR-23 — PC health and logs on the phone
- From: lead (2026-11-19): see the agent's logs on the phone in a dedicated tab, plus a line or two on the main screen saying whether the system is working, including an "all good" health check.
- What:
  - Protocol: `agent.status` (health ok/warn/error, a one-line summary, up to 16 checks, capturing, PC time) and `agent.log` (batched lines: time, level, source, text), PC → phone; command `agent.sync` (phone → PC) returns the status and the last 200 lines. Fixtures for all three.
  - Agent: `ssc_core::logbus` replaces the scattered `eprintln!` calls (stderr unchanged, plus a 200-line ring and a live feed). The pipeline sends status every 15 s and right away when a fact changes, and forwards new lines in 0.5 s batches. These sends never log their own failures (no feedback loop). Health checks in `apps/agent/src/health.rs` (pure, unit-tested): agent, capture, Screen Recording, Accessibility, Microphone, answer-model keys (`Secret::is_empty`, no new `expose` site), Wi-Fi link (LAN TLS), last answer, last screen read.
  - Privacy: the log feed carries operational lines only; the `SSC_DEBUG_ANSWERS` prompt dump goes to stderr directly and never into the hub.
  - Phone: a health line under the link status on every screen (the PC's summary; "Not connected to the PC"; or "No word from the PC for N s" after 45 s without a status). A "Logs" tab (marked • when health isn't ok) with the checks, the lines newest first, an All/Problems filter and Refresh. It syncs on every reconnect of a confirmed pairing and on pairing.
- Bug found on the way (phone, pre-existing): re-pairing cleared the saved link state, but the old link's `stop()` flushed its stale seq state back into the same key. The new link then restored it and dropped the new PC's first frames as replays ("Waiting for PC…" forever). The extra agent.status/agent.log traffic made it deterministic in e2e. Fix: the link state is tagged with its pairing's `room_id`; only the active pairing (`ssc.link.room.v1`) may read or write it; untagged pre-fix state is still accepted so existing pairings keep their counters.
- Status: accepted (contracts-v1.10).
- CR-22b (2026-11-19, lead: "⌘⇧5 does it instantly"): the image grab no longer waits on Accessibility at all. The window server names the front window (<1 ms), the pixels are captured at once, and the AX text is read on a parallel thread and included only if it is ready within 40 ms after the capture and comes from the same app. Measured on this Mac (release): 69 ms for the whole grab (capture ~60–75 ms warm, the first capture after launch ~180 ms), with AX itself failing after 132 ms. Local-only mode (text only) keeps the AX-first path.

## CR-23b — Screen read: right window, visible capture, no silent fallback, follow-ups on the screenshot (plan items A, B, E, G)
- From: lead (2026-11-19): on a browser quiz ("Name That Fish!"), every answer described only the top bar ("No question found", "10", "Time's Up 0 of 14", "question and fish image are blank"), while a direct screenshot to Qwen or Gemini answered correctly.
- A: the fast path took the window server's *first* normal window, which can be a browser hover card or bubble lying over the page, so the capture was just that strip. `pick_front_window`: the front app is the owner of the frontmost normal window, and the capture is that app's frontmost window of at least 300×200 pt. Unit test with a hover card over the page.
- B: Screen cards carry a thumbnail of what was captured (`answer.start.thumb`, a JPEG data URL ≤480 px, ≤30 KB, under the relay's 64 KB frame; 19 KB measured). Tap to enlarge. Plus a log line: `screen read: captured <app> window W×H pt -> image W×H (N KB), N chars of window text, N ms` (metadata only).
- E: in cloud mode a screen answer without an image is not attempted. The card says "Couldn't capture the screen: <reason>", the health line shows the error, and no model call is made. Local-only mode keeps its text path.
- G: a follow-up typed on a Screen card runs on the same screenshot with the user's question and the earlier answer (`screen.v4.md`: `{{question}}` carries the window and "The user asks: …", `{{answer}}` the earlier answer). No new capture.
- Not done yet (pending the lead's decision): routing of personal versus general questions (recommended: self-flag `NEEDS_ME` in a minimal Assist prompt) and the minimal Assist prompt itself.
- Status: accepted (contracts-v1.11).

## CR-24 — Standing instructions (typed, from a file, or a screenshot), on per session
- From: lead (2026-11-27): a separate "instructions" section, a spin-off of memory. Instructions can be added from the current screen, a file or text. Each stays on for the session until it is turned off. All stay listed so they can be reused, and the user removes them later. Decisions: they apply to **all answers**. Adding from the screen is **one step** (no review), and the **screenshot itself is kept** as a "memory attachment". They are managed on **phone and PC**. An instruction is on **until the session ends or it is turned off, whichever comes first**, and every session starts with all of them off. It doesn't affect the profile or other memory.
- What:
  - DB `contracts/db/0003_instructions.sql` (schema v3): `instructions (id, kind text|file|screen, title, body, mime, image, thumb, created_at, updated_at)`. **Exception to "no images stored"**: `image` and `thumb` hold the screenshot the user saved, screen rows only (CHECK). Both schema tests allow exactly these two columns. Whether an instruction is on is **not stored**: the pipeline holds it, and it is cleared on `end_session`, `discard_session` and agent quit. A session here is a capture session. With no capture running, an instruction stays on until it is turned off or the agent quits.
  - `ssc-memory`: `add_instruction`, `add_instruction_file` (pdf/docx/md/txt via the doc text extractor), `update_instruction` (keeps the image), `instruction` (with image), `instructions` (newest first, no image), `delete_instruction`. Limits: 8000 chars of text (a longer file is cut), 200-char title (blank = first line), 200 saved.
  - Protocol: `instruction.list` (PC → phone) sends the saved list with `active`, `has_image` and an optional thumbnail. It is split into parts under the 64 KB frame cap (`rev`/`part`/`parts`; an item too big alone loses its thumbnail, then text). `notice` explains a failed command. New commands: `instruction.list`, `instruction.add` (typed, turned on), `instruction.screen` (captures the PC's focused window, saved and on, one step), `instruction.update`, `instruction.set_active`, `instruction.delete`. Fixtures valid and invalid.
  - Prompts: new `{{instructions}}` prefix slot (rendered with its own header, empty when none is on) in `cue.v3`, `fact.v2`, `objection.v2`, `expand.v2` and `screen.v5`. Post-call prompts don't take it. Budget: 1500 tokens cloud, 300 local. Screenshot entries name their attached image, and text entries are filled in the order they were turned on. In cloud mode the first **2** active screenshots are attached as images, **before** any screen image. `screen.v5` says the last image is the screen being answered and the earlier ones are the user's instructions. Further screenshots, and every screenshot in local-only mode, go as their window text.
  - Capture: same grab as the screen hotkey. In cloud mode, no image means nothing is saved, and the phone gets "Couldn't capture the screen: <reason>". In local-only mode the capture is text only.
  - PC: settings section "Instructions" (add text, add files, on/off, edit, delete; thumbnails). Hotkey `hotkeys.screen_instruction` (default `Alt+Shift+I`, ⌥⇧I) and tray item "Save screen as instruction". Six new IPC commands, reviewed in `security_ipc.rs`.
  - Phone: "Instructions" tab with "Add from PC screen", New (typed), On/Off, edit, delete (confirm tap) and the PC's notice. The tab label and a Live-screen link show how many are on. The list is fetched on every connect. Files from the phone are not done yet: they need chunked upload (the two-way input work).
- Cost: each attached instruction screenshot is ~1.6k input tokens on **every** cloud answer while it is on. With Groq's 8k tokens/min, one active screenshot plus a screen read uses ~3.2k of it, so the router falls back to Gemini sooner.
- Status: accepted (contracts-v1.12).


## CR-25 — Multi-capture stack: several captures, one question, sent from the phone
- From: lead (2026-12-01): instead of one screenshot, capture the screen several times (adjusting it in between: scrolling, switching windows), then send all of them together with an optional typed question. Decisions: the stack, the question box and Send live **on the phone**; one stack holds at most **6** captures.
- What:
  - Protocol: `screen.stack` (PC → phone): the stack, oldest first (`id`, `title`, optional `thumb`), `max`, and a `notice` when the last stack command failed. Split into parts like `instruction.list` (`rev`/`part`/`parts`; thumbnails are ≤30 KB, so one or two per 64 KB frame). Commands: `stack.list`, `stack.add` (capture the focused window into the stack), `stack.remove {id}`, `stack.clear`, `stack.send {text?}`. `answer.start.shots` (2–10): how many captures a multi-capture answer was given; `thumb` is the first. Fixtures valid and invalid.
  - Pipeline: the stack lives only in memory (never stored), emptied by `stack.send`, `stack.clear` and agent quit; it is not tied to a capture session (the screen hotkey works without one either). Same capture as the screen hotkey: in cloud mode a capture without an image is not added and the phone gets "Couldn't capture the screen: <reason>"; local-only mode captures text only. A full stack is refused before capturing. `stack.send` answers through the screen prompt with every capture's image in order (after any instruction screenshots) and each capture's window text under its own header, clipped to an equal share of 6000 chars. "Again", "Shorter", "Number" and follow-ups on a stack answer reuse all its captures and keep the typed question (this also fixes "Again" on a screen follow-up, which used to drop the follow-up question).
  - Router: a route can cap the images per request (`Route::max_images`). A prompt with more images skips that route (`skipped (too many images)` in the debug log) instead of getting a provider 400, which never fails over. Groq is capped at **3**: its vision docs say 3 in one place and 5 in another (checked 2026-12-01), so the lower figure is used. A stack of more than 3 images (instruction screenshots included) is answered by Gemini.
  - Prompts: `screen.v6.md` (was v5): captures may be several, read together in order. Overlap between captures is the same content (the user scrolled), and the question may be in one capture while what it needs is in another. The capture images come last; images before them are instruction screenshots.
  - PC: hotkey `hotkeys.screen_stack_add` (default `Alt+Shift+A`, ⌥⇧A) and tray item "Add screen to stack (send from phone)".
  - Phone: Live screen, under "Read PC screen": "Add PC screen to stack (n/6)", the captures (thumbnail, window, Remove), a question box (optional), "Send n captures" and Clear. The PC's notice shows under the add button. The stack is fetched on every connect. A screen card from a stack says "n captures (first shown)".
- Cost: each capture is ~1.6k input tokens; a full stack is ~10k, so it always goes to Gemini (first token 1.5–10 s measured on single screenshots).
- Not done: no eval run of `screen.v6` on real multi-capture screens yet (the deterministic tests check what reaches the model, not how well it answers).
- Status: accepted (contracts-v1.13).

## CR-26 — On-screen overlay: answers on the phone, the PC, or both
- From: lead (2026-12-17): the user picks where answers appear: the phone (for high-stakes calls or close scrutiny) or an overlay on the main screen. The overlay must never take focus, must sit above other windows, must be hidden from screen readers and window scrapers, and must not show in a screen share. This is also the base for the teleprompter (later CR).
- What:
  - Config (`ssc-core`): `[overlay]` with `answers_to` = `phone` (default) | `overlay` | `both`, `opacity` 0.2–1.0 (0.85), `width` 280–900 (440), `height` 120–900 (320), `font_size` 11–28 (15), and an optional saved `position`. Out-of-range values are clamped on load and save. Hotkey `hotkeys.overlay_toggle` (default `Alt+Shift+O`, ⌥⇧O).
  - Pipeline: `display::DisplayTee` wraps the transport. `answer.start`/`answer.delta`/`answer.end` go to the overlay feed when the target includes the overlay and the overlay is **live**, and to the phone when the target includes the phone or the overlay isn't live (fail-safe: an answer is never dropped because the overlay isn't up). Everything else goes only to the phone. With no phone connected, an answer the overlay showed counts as delivered. The target switches without a restart.
  - Window (macOS): a `tauri-nspanel` NSPanel at `NSStatusWindowLevel` (25), non-activating (style mask applied through the panel so WindowServer's activation-prevention tag is set too: without it an ⌥-click activated the agent, measured), never key or main, on all Spaces and over full-screen apps, `sharingType = none` (Tauri `contentProtected`), out of the accessibility tree (`setAccessibilityElement(false)` on the panel and its view, `aria-hidden` on the page). Click-through by default; holding ⌥ alone makes it take the mouse (drag by the top bar; the position is saved only while interactive).
  - Capture self-test, on first show: a native magenta square is drawn at the panel's top-left and captured through ScreenCaptureKit. **Hidden** needs both proofs: under 5% of the square was captured AND the window reports `sharingType == none`. Captured (≥50%) is **Visible**; anything else is **Unknown**. The overlay is live only when it is shown and the verdict is Hidden; otherwise answers go to the phone and the overlay shows why.
  - PC UI: a "Display" section in settings (target, opacity, size, font size, show/hide, reset position, self-test status) and a tray item "Show / hide overlay". The overlay page is receive-only: its capability allows only `event.listen`/`unlisten` and window dragging, and it renders with `textContent` only (enforced by `tests/security_ipc.rs`).
- Measured on macOS 26.2 (25C56): `sharingType = none` hides the window from ScreenCaptureKit and `screencapture`; Zoom whole-screen share and ⌘⇧4 confirmed it by user test against Pluely. Reports that it is broken since macOS 15 don't hold on this build. A phone camera still sees it.
- Verified live: plain click passes through to the window below with no focus change; ⌥-click is taken by the overlay with no focus change (3/3 runs); self-test Hidden with protection on, Visible with it off (debug-only `SSC_OVERLAY_UNPROTECTED`). The first self-test drew its probe in the web page and said Hidden before the page loaded (fail-open); fixed by the native probe and the two-proof rule.
- Not done: Windows/Linux (the overlay is never live there, so answers stay on the phone); switching the target from the phone; the teleprompter.
- Status: accepted (contracts-v1.14; no wire-protocol change).

## CR-27 — Interactive overlay (Pluely-style), call-audio echo guard, transcript strip
- From: lead (2026-12-18): the CR-26 overlay was read-only cards; the user still needed the phone or hotkeys for Again, follow-ups, the screen and the stack. Make the overlay a compact control panel that works like Pluely's: point and click inside it without disturbing the app underneath, drag it by a handle, actions on a left rail, the main area for answers (and the teleprompter later).
- What:
  - Window: no longer click-through, no ⌥-hold. The panel takes the mouse while the pointer is over it but cannot become key (`canBecomeKeyWindow` reads a flag), so clicks never move focus. Clicking into its text box sets the flag and makes it key; Enter, Esc or blur clears it and orders the panel out and in, which hands key back to the window underneath. Measured with a stand-in app: button clicks leave the other window key and its keystrokes untouched; typing in the box is the one visible moment (the other window resigns key, as a browser `blur`), and focus returns on Enter/Esc. The cursor stays an arrow everywhere (an I-beam over "nothing" in a screen share would give the panel away).
  - Layout: top bar (drag grip, status, profile, collapse, hide), left rail (Listen, Answer, Screen, Answers, Transcript, Stack, Notes, Display), main area (answer cards with Again/Shorter/Number/Follow up/Expand/Pin/👍👎, quick chips "What should I say?"/"Follow-up questions"/"Fact-check"/"Recap", ask box). Display: size S/M/L/XL, opacity, show my lines.
  - Commands: one Tauri command, `overlay_action` (tagged enum, unknown kinds rejected), callable only from the overlay window. Phone commands pass `overlay::allowed` (no memory, contact or instruction edits/deletes) and are injected into the pipeline's command stream (`DisplayTee::inject`), so they run through the phone's handler. While the overlay is live the tee also mirrors `agent.status`, `session.*`, `transcript.partial`, `instruction.list` and `screen.stack` to it.
  - IPC hardening: `build.rs` declares an app command manifest (without one, Tauri lets every window call every command). The settings window's capability grants its commands; the overlay's grants only `overlay_action`. `tests/security_ipc.rs` checks the manifest against the handler list and both capabilities.
  - Audio: `listen_mic` (default on) — the mic is transcribed for "me:" context and the summary; answers still trigger on call audio only. `echo::EchoGuard` drops mic segments whose words (≥3, ≥60%) appeared in the call audio of the last 15 s: without headphones the mic hears the other side through the speakers, and those copies were reaching the transcript and the model as the user's words.
  - Overlay transcript: a persistent strip (last two lines plus the one in progress) and a full Transcript view; their lines and the user's are labelled and kept apart; `overlay.show_my_transcript` (default on) hides the user's lines from the display only.
- Verified live by the user (2026-12-18): layout, actions, transcript split with speakers on.
- Status: accepted (contracts-v1.15; no wire-protocol change).

## CR-28 — Teleprompter (Phase 2: library, imports, manual and paced scroll)
- From: lead (2026-12-18): the user wants to load a script and read it from the overlay at an adjustable size and opacity, with manual scroll as the base mode. Decisions (user): the library lives in Settings and runs in the overlay; sources are paste/.txt/.md, PDF/DOCX and audio/video files. Voice-follow auto-scroll and the off-script bookmark are Phase 3 (next CR).
- What:
  - Storage: migration `0004_scripts.sql`, table `scripts` (id, source typed|file|media, source_name, title, body, words, timestamps). Text only: an imported recording is never stored, only its transcript. Limits: 200 000 characters a script, 500 scripts. `ssc_memory::scripts` (CRUD; documents through the existing `ingest::extract_text`).
  - Recordings: `ssc_pipeline::media` decodes with macOS's `/usr/bin/afconvert` (mp3, m4a/aac, wav, aiff, caf, and the audio of mp4/m4v/mov) to 16 kHz mono and transcribes with the local whisper model (`ssc_stt::media::transcribe`, needs `local-stt` and the downloaded model). `afconvert` writes only to a file, so the decoded copy goes to a 0700 temp folder that is removed as soon as it is read, on error too. This sits in `ssc-pipeline`, so `ssc-stt` and `ssc-audio` (live call audio) still never touch disk (`ssc-stt/tests/no_disk.rs` unchanged). Refused while capturing (it would slow live STT) and over 2 hours. Measured (release, small.en): 71 s of speech in 12.2 s including model load; a 3 s mp4 word for word in 0.9 s.
  - Settings → Teleprompter: paste/type, import documents (file input, bytes over IPC as for instructions), "Import audio or video…" (native picker opened from Rust via `tauri-plugin-dialog`; the page never passes a path and gets no dialog permission), list with words and reading time, edit, delete, "Open in overlay". New settings commands: `list_scripts`, `get_script`, `add_script_text`, `add_script_file`, `import_script_media`, `update_script`, `delete_script`, `prompter_open`.
  - Overlay → Prompter view: script picker, text under a fixed reading line (30% down, edges fade), mouse-wheel scroll, click a paragraph to bring it to the line, play/pause at a speaking pace in words a minute (60–300, the scroll speed is the text height per word × pace), text size, back to start; pace, size, last script and each script's position are remembered on this Mac. New read-only `overlay_action` kinds: `scripts`, `script` (text only while the overlay is live, i.e. proven hidden from capture, like answers), `prompter` (the view is on screen).
  - Hotkeys: `prompter_play` ⌥⇧P (always; shows the prompter, then plays/pauses). `prompter_back`/`prompter_forward` ⌥⇧↑/↓ and `prompter_slower`/`prompter_faster` ⌥⇧←/→ are registered only while the prompter is the open view of a visible, expanded overlay, so these keys stay with other apps otherwise.
- Verified: unit tests (store, WAV parsing incl. WAVE_FORMAT_EXTENSIBLE from video input, paragraphing, temp-folder privacy and removal, real afconvert decode of `say` output, overlay action parsing and replies, prompter-key gating); real whisper on an mp4 (ignored test, `SSC_MEDIA_TEST`); prompter page behaviour in headless Chrome against a mocked bridge (21 checks: pace within 3%, reading line, wheel/click jumps, per-script position, size change keeps the place, hotkey commands, keys released on leaving the view).
- Status: accepted (contracts-v1.16; no wire-protocol change; DB schema v4).

## CR-29 — Teleprompter scripts keep their document's styling
- From: lead (2026-12-18): a PDF script came out as broken sentences with stray fragments, and with speech and directions in one style. The user's scripts tell them apart only by font, weight and colour (here: speech Carlito regular, directions Carlito Italic, "SAY (while …):" labels Carlito Bold dark green, headings bold grey).
- Cause (measured on the user's PDF): no words were lost (3,772 either way). pdf-extract writes a blank line after every printed line, which the prompter took for paragraph breaks, and it outputs text in content-stream order, which put a list's numbers after the next block. It also ignores the `g`/`rg`/`k` colour operators and exposes no font per character.
- What:
  - `vendor/pdf-extract` (0.9.0, MIT, via `[patch.crates-io]`, not a workspace member): `OutputDev::output_character_styled` with each character's BaseFont name and fill colour; `g`/`rg`/`k` set the fill colour. `VENDORED.md` records the patch.
  - `ssc_memory::rich`: `RichDoc` = styles (font family, bold, italic, mono, document colour, colour for the dark overlay, size, size relative to the body text, word count, sample) + blocks (gap above, indent, runs of styled text). PDF: lines rebuilt from baselines and sorted by position (fixes list numbers), paragraphs from line spacing / size changes / list markers, continued over page breaks, page numbers dropped, fake-bold double strikes and ligatures handled, line-end hyphens kept without a space. DOCX: run bold/italic/colour/size/font, heading styles from styles.xml, list paragraphs. Colours for the overlay keep their hue and reach 7:1 contrast on its background; near-neutral ink becomes the default text colour.
  - Storage: migration `0005_script_styles.sql` adds `scripts.rich` (JSON, validated on read) and `scripts.spoken` (style indices read aloud; default the body style). Editing the text in Settings drops the styling (an edit is plain text). Text or styling that fails falls back to the plain import.
  - Prompter: styled blocks (weights, slants, monospace, colours, sizes capped at 0.85–1.35×, spacing and indents scaled for prompter size); styles not read aloud are dimmed. Values are set per CSS property from validated numbers and `#rrggbb`; text through textContent.
  - Settings: "styled" in the list and a Styles panel per script (sample in its style, colour swatch, font/size/words, "read aloud" ticks); new command `set_script_spoken`. Phase 3 voice-follow will listen only for the ticked styles.
- Verified: unit tests (lines/paragraphs/list order/page breaks/page numbers/fake bold/ligatures/hyphens, font-name parsing, overlay colours over all hues, validation, DOCX runs/headings/lists, store round-trip and edit-drops-styling); the user's PDF (0.7 s, 265 blocks, 7 styles, 3,772 words, sentences whole, list numbers in place); headless Chrome against the real output (prompter: 7 styled checks + screenshots reviewed; Settings Styles panel: 5 checks).
- Limits: multi-column pages are read across both columns; scanned PDFs have no text to read.
- Status: accepted (contracts-v1.17; no wire-protocol change; DB schema v5).

## CR-30 — Teleprompter voice-follow (Deepgram or local Whisper)
- From: lead (2026-12-18): choose the speech engine in the prompter. Deepgram is fast enough to follow the voice closely; local Whisper reports 1–2 s late, so the prompter should scroll smoothly at the speaker's pace and keep text ahead of them, since the exact current word matters little.
- What:
  - `ssc_pipeline::follow::norm`: words reduced the way speech-to-text writes them (lowercase, no punctuation, numbers spelled out: "1,200" = "one thousand two hundred", "%" = "percent", "&" = "and"), and a word likeness (same / same stem / one or two letters off for longer words).
  - `follow::align`: the script's read-aloud words (only styles ticked "read aloud"; plain scripts whole, as a one-style `RichDoc::from_plain`), each tied to its spot on screen (block, run, UTF-16 range). The last 12 heard words are matched (Smith-Waterman) around the current place; otherwise a word-pair index looks across the whole script for a skip or a jump back, with a stricter bar. 8 heard words without a match = off script, with a bookmark; the next match anywhere picks up. Pace = tokens/s measured between matches (EMA, 0.8–5 w/s). No model in the loop: deterministic and unit-tested.
  - `follow::session`: mic + chosen engine + aligner, apart from capture sessions. Deepgram only in Cloud mode with a key; Whisper needs the local model (partials every 700 ms here). Errors say which is missing.
  - Agent: overlay actions `follow {on, engine, script}` and `follow_seek {token}`; events `overlay:follow {token, state, bookmark, rate, age_ms, speaking, jumped, lead_s}`. The mic stops when the prompter view closes, the overlay hides, or a start races a hide. `script` replies carry `tokens`; plain scripts come as a one-style document. The snapshot lists usable engines.
  - Overlay: mode picker beside Play (Pace / Voice · Deepgram / Voice · Whisper, remembered; unusable engines disabled). In voice modes ▶ / ⌥⇧P starts and stops listening; the speed shows the measured pace. The text scrolls smoothly to the last heard word + pace × time since, capped at `lead_s` ahead (Deepgram 2.5 s, Whisper 4 s; 1 s when speech pauses); no drifting back except on a jump. The paragraph being read is marked. Off script: the text holds, a chip offers the bookmark; scrolling by hand then is just looking. A hand scroll while following tells the agent where reading continues.
- Verified: aligner tests (straight reading and pace, paraphrase/fillers/misheard words, numbers, skip ahead and back, off script and return, short common phrases don't jump, seek, UTF-16 offsets); session test with a fake engine; engine availability (never Deepgram in Local mode). Overlay in headless Chrome: 22 voice checks (tracking within 2 lines, lead cap, no back drift, jumps, off-script chip and bookmark, seek, refusal shown, mode switch) + the 28 earlier prompter checks. Real speech eval (`tests/follow_eval.rs`, ignored: macOS `say` → local Whisper in real time, with an ad-lib, a skip and a jump back): median place error 0.9 words, p90 2.7; ad-lib flagged; skip and jump back found 2.3 s into their sentence.
- Limits: one speaker (the mic); Deepgram streams the mic while listening (billed per minute); not yet on the phone.
- Status: accepted (contracts-v1.18; no wire-protocol change; no DB change).
