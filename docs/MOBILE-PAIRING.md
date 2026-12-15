# Phone pairing protocol (desktop side, S8b)

Gestu Desktop 3.0.4 and Android FOSS 3.0.2-mesh support encrypted LAN pairing for approvals. Earlier desktop versions use an incompatible HTTP listener. Update both apps before pairing.

## Optional chat and memory sync

[Selective sync v1](PERSONAL-SYNC.md) is available through Relay. Android Mesh keeps the shared copies under **Paired computer**. Only explicitly selected chats and saved memories are shared. Daily logs stay private. The LAN transport has no personal sync endpoint.

## Flow

1. On Android, open **Activity → Project Manager → On my network**. Tap **Allow local network access** if shown. If access was denied, use **Open settings → Permissions**. Returning to the form does not submit the code.
2. In Windows Settings choose **Pair phone**. Enter the displayed address and six-digit code on Android and tap **Pair**. The window lasts three minutes and permits five attempts.
3. Check all eight groups of the certificate fingerprint against the Windows screen. Cancel if they differ. Only **Fingerprints match. Pair** sends the code and device name to `POST /pair`.
4. The desktop returns a 256-bit bearer token once. The phone stores it and the confirmed certificate in secure storage. The desktop stores a SHA-256 hash of the token.
5. **Revoke** on Windows invalidates the device. Tokens expire after 90 days. **Unpair** on the phone removes its copy.

## Transport

Windows starts a TLS listener on an ephemeral port only when the user opens a pairing window. It generates a fresh key in memory and a self-signed certificate for the displayed IPv4 address. The phone reads the public certificate in an initial handshake that it deliberately rejects without sending HTTP data. Both screens show the first 16 bytes of the certificate SHA-256 digest in eight uppercase hexadecimal groups.

After confirmation, the phone trusts the selected certificate for this connection, pins its public key and verifies the IP address. Pairing and subsequent requests use HTTPS with redirects disabled. The rest of the app keeps its normal trust configuration. A previously saved HTTP link requires unpairing and pairing again.

A successful pairing keeps the listener running until the desktop exits or a new LAN window replaces it. After a restart, pair again. An unused window closes after expiry. `mobile.port` contains the port, IP and TLS flag only.

## Endpoints (all JSON)

Pairing (pre-auth, only during the 3-minute window):

```
POST /pair        {"code":"123456","device_name":"Pixel 9"}
→ 200 {"ok":true,"token":"<64 hex>","device_id":"<uuid>"}
→ 401 {"error":"wrong code","attempts_remaining":4}
→ 404 {"error":"pairing window closed"}
```

Authenticated (`Authorization: Bearer <token>`):

```
GET  /needs-you   → {approvals, awaiting_review, pending:[{gate,id,summary}]}
GET  /projects    → {ok, projects:[{id,name,root_path}]}
GET  /tasks?project_id=… → {ok, tasks:[{id,title,status,safety_preset,conversation_id}]}
POST /approve     {"gate":"action","id":42,"approve":true}  → {ok, resolved}
POST /dispatch    {"project_id":"…","prompt":"…","title"?,"preset"?} → 202 {task_id}
```

Semantics are identical to `gestu-cli` (same bridge): presets and
consent gates apply exactly as on desktop. Errors are
`{error:"plain-language message"}` — display verbatim.

## Relay transport (implemented)

Queue/claim flow (`src/relay.ts` in pro-proxy; desktop client
`relay_client.rs`):

1. Desktop registers `POST /relay/pair/start {desktop_id,
   desktop_pubkey, code_hash}` (code generated locally, only its
   SHA-256 leaves the machine; record TTL 5 min).
2. Phone: `GET /relay/pair/pubkey?code_hash=…` → `{desktop_pubkey}`
   (rate-limited; pubkey is public by design).
3. Phone mints `device_id` + mailbox secret, seals
   `{secret, device_id}` to the desktop pubkey (ephemeral X25519 +
   HKDF-SHA256(`gestu-relay-v1`) + AES-256-GCM), then
   `POST /relay/pair/complete {code, phone_name, phone_pubkey,
   envelope_b64, secret_hash, device_id}`.
4. Desktop claims by code (`POST /relay/pair/claim`), decrypts the
   envelope and stores the pairing. The inbox carries sealed commands
   (`approve`, `needs_you`) and sealed replies. `POST /relay/ack`
   deletes processed messages. `POST /relay/revoke` deletes the
   device record.

Envelope wire format (both directions): `b64(ephemeral_pubkey(32) ‖
nonce(12) ‖ ciphertext+tag)`. The relay stores only SHA-256(secret)
for bearer auth and never sees codes, secrets, or plaintext.

Deploy (one time, from `Gestu/cloudflare/pro-proxy`):
`npx wrangler deploy`. Smoke-test the five endpoints with curl
(pair/start → pair/complete → pair/claim → send → inbox → ack)
using the shapes above; handlers are covered by `test/relay.test.ts`
(fake-KV, through the real `worker.fetch`) in CI.

## Windows relay checks from 3.0.3

The inbox and bot queue share one timer. With a healthy connection and
no pending approvals, the default delays between rounds are as follows.

| Time since pairing, app start or last interaction | Delay |
| --- | --- |
| First minute | 2 seconds |
| 1 to 5 minutes | 15 seconds |
| 5 to 30 minutes | 5 minutes |
| 30 minutes or longer | 30 minutes |

A new local approval, **Check now**, an interactive command or a bot
job restarts the fast window. A passive `needs_you` query refreshes
recent contact without restarting the fast window. Pending approvals
keep the delay at 15 seconds or less. Inbox failures back off from 15
seconds to five minutes without shortening a longer idle delay. An
inbox HTTP 429 pauses checks for at least five minutes. Total Privacy
suspends periodic checks. Unpairing stops the loop.

The relay cannot wake the PC on arrival. A phone request can time out
or a bot job can wait until the next check. **Keep relay responsive**
opts the current pairing into two-second checks even when idle.
Connection failures and rate limits still take precedence.

## Client guidance

- Show "Needs you" count as a badge/tab; poll `needs-you` while
  foregrounded (no push in v1; the desktop already fires Windows
  toasts).
- Approving from the phone writes the same ledger entries as a
  desktop approval — there is no separate trust path.
- Store only the token; on 401, prompt re-pairing.

## Review project memory on Windows

The desktop **Project memory** card connects to a separate local Project Manager host. The Relay commands below work independently. A normal Windows installation uses its existing profile. A build with the `project-lab` feature uses a separate Desktop Lab profile.

1. In the local Project Manager, open **Devices** and create a Windows code for the project.
2. In Windows Settings, find **Project memory**, enter the code and choose **Connect and cache**. The code expires when the host stops.
3. Review a published fact with **Review and save**. If an existing fact differs, choose **Compare versions**. Confirm **Save on Windows** or **Replace on Windows** only after checking the proposed text and category.
4. To send a Windows memory in the other direction, choose **Offer a Windows fact**, review it and select **Send for review**. Publishing it requires a separate decision in the project inbox.

While connected, the card refreshes the published project view. The last view is cached in encrypted settings. A refresh leaves saved Windows memories unchanged. **Clear cached project** removes that view and keeps the memories you saved.

## Project Manager commands (relay only)

The phone's Project Manager tab (inside its Activity window) drives
the desktop over the same sealed mailbox. All commands are the
usual E2E envelopes; replies use the matching `_result` type:

- `pm_snapshot` → snapshot payload: `turbo` (Full Access state),
  `safety_preset`, `active_model`, `local_model_id`, `models`,
  `projects[].tasks[]` (id/title/status/prompt/preset/
  result_preview/timestamps), `finalized[]` (Done/Cancelled jobs
  for the Activity window), and `conversations[]` (id/title/
  updated_at/message_count, newest first — the phone's picker).
- `pm_new_task {project_id?, title, prompt, preset?}` → new job,
  pinned to the local on-device instance when configured.
- `pm_retry_task {task_id, preset?}` → re-runs a job as a new task
  (phone sends preset `standard` for roadblock override).
- `pm_task_action {task_id, action: cancel|keep|discard}`.
- `pm_chat {text, conversation_id?}` / `pm_chat_history
  {conversation_id?}` — no id targets the dedicated Phone Project
  Manager thread; an id continues that desktop conversation
  (history reply echoes `conversation_id` + `title`).
- `pm_set_turbo {enabled}` → sets Full Access bool AND safety
  preset (FullAccess on, Safe off).

Every phone-originated mutation (approve/deny incl. edited plans,
job start/retry, keep/discard/cancel incl. async outcomes, Turbo
flips) is recorded as a `[Phone] …` status note in the PM
conversation, which is also what the phone's chat history reads.

### Automatic job updates in the Android and Windows development builds

A phone can request `pm_snapshot` with `job_sync: 1`. A compatible desktop returns a 16-character hex `job_cursor` in the snapshot. If it is absent, use **Refresh**. The original command still accepts requests without the flag. An explicitly selected project that disappears cannot silently redirect a new task to another project.

A reply above 12,000 bytes of JSON uses the first page of a bounded snapshot. Read the remaining zero-based parts with `pm_snapshot_page {cursor, part}`. Each part carries the same cursor and count, with up to 8,192 bytes encoded as Base64 in the sealed message. Assemble at most 64 parts (512 KiB) before decoding UTF-8. A page expires after four minutes or when the desktop releases the snapshot. Missing or mixed pages leave the previous list intact.

The existing `needs_you` check can carry `jobs` with the last accepted cursor. It returns approvals as usual. A changed list adds `jobs {base, next, put, remove}` to the reply. Entries are scoped to both project ID and task ID. A matching prompt can be reused. If nothing changed, the reply omits `jobs`. The previous baseline survives a dropped reply. Approval data takes priority when the envelope is full.

The phone replaces rows together only when the base matches. A stale cursor, changed project list or oversized update can require a new snapshot. Android attempts one reload without rereading chat. On failure the user can tap **Refresh**. No extra periodic Relay call is needed. The separate local browser link receives only the job fields approved on Android.

The relay allows 600 sends/device/hour. Poll history
no faster than ~15s, bound each exchange's inbox attempts, and
back off for several minutes on a 429 "too many messages" instead
of retrying in a tight loop. Manual Refresh always retries now.

## Bot ingress (Slack / GitHub / generic → harness jobs)

Third-party services reach the desktop through the relay — your PC
never listens on the public internet:

- Hook URL: `POST https://api.gestu.ca/relay/bot/hook/{alias}/{secret}`
  where `{alias}` is this desktop's bot alias (generated on first
  relay poll; find it in the desktop log line `relay bot hook:`)
  and `{secret}` is the Worker's `BOT_SHARED_SECRET`.
- Auth (any one): secret in the URL path, `x-gestu-bot-secret`
  header, Slack's legacy verification `token` form field, or a
  GitHub `x-hub-signature-256` HMAC when `BOT_GITHUB_SECRET` is set.
  Unset secrets answer 503 — ingress is never open by default.
- Payloads: Slack slash commands (form-encoded; answers
  immediately with an ephemeral "working on it", then posts the
  result back to `response_url` when the job settles), GitHub
  webhook JSON (event + PR/issue title + URL composed into the job
  prompt; `issue_comment` events carry the comment body and
  `check_run` events carry the CI name/conclusion — both route the
  result back as a comment on the issue/PR when
  `BOT_GITHUB_TOKEN` is set), or generic JSON
  `{text, source?, reply_ref?, project_id?, preset?}`.
- The desktop drains the queue on its normal relay poll, starts
  each message as a PM job (named project via `project_id`, else
  the first project), and records a `[Slack]`/`[GitHub]`/`[Bot]`
  audit note in the PM conversation. Bot job text rides in the
  clear through the relay KV queue (TTL 1h) — Slack/GitHub already
  hold that text; phone↔desktop E2E sealing is unchanged.
- Operator setup: `wrangler secret put BOT_SHARED_SECRET`
  (optionally `BOT_GITHUB_SECRET` for GitHub HMAC), then point the
  Slack app / GitHub webhook at the hook URL above.
