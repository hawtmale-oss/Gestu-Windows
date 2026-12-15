# Selective phone sync v1

Windows 3.0.2 implements the desktop side. Android 3.0 understands pairing and Project Manager commands. It does not yet send these personal sync requests. There is no live phone transfer to enable on Android 3.0.

## On Windows

Choose **Settings → Developer & Diagnostics → Pair via relay**. Keep an existing relay pairing if present. Under **Chat & memory sync**, enable the current phone and select individual chats and saved facts. Up to 64 items can be selected. Pairing alone shares nothing through this protocol. Total Privacy pauses the feature. A new or revoked pairing cannot reuse the previous selections. Turning off sync clears the list and unresolved changes on the PC. It cannot erase previously downloaded copies on a disconnected phone.

A regular chat exposes its title and visible user and assistant text. Saved facts expose their key, category and text. The sync feed excludes archived chats, daily logs, pinned notes, attachments, generated files, reasoning, tool calls and tool results. Sensitive information typed into an ordinary message remains part of the message. Existing remote Project Manager commands are a separate feature.

Windows applies compatible edits to the local store. A simultaneous edit to the same value creates a review card. The user can keep the PC version, accept the phone version or approve a proposed deletion. A second PC change invalidates a stale acceptance. Received messages only update history. Sync does not start inference or execute an action.

## Transport and compatibility

Use the existing paired, sealed relay exchange described in [Mobile pairing](MOBILE-PAIRING.md). No extra PC poller, public endpoint or LAN route is added. A compatible client should pull the catalog on foreground refresh, reuse the last cursor and fetch individual streams only when needed. Back off on missing replies. A legacy desktop, disabled sharing, an expired pair or Total Privacy can produce no response. Do not send persistent background probes.

From Windows 3.0.3 the [relay interval](MOBILE-PAIRING.md#windows-relay-checks-from-303) can reach 30 minutes while idle. The phone cannot wake that timer. Use **Check now** on the PC for an immediate check or turn on **Keep relay responsive** before remote use.

The type is `personal_sync`. Version 1 requires an alphanumeric or hyphenated request ID up to 48 characters. The response type is `personal_sync_result`, with matching `v`, `request` and a `body`. The examples show the plaintext inside the sealed exchange.

```json
{"type":"personal_sync","v":1,"request":"sample-1","body":{"op":"pull","stream":"catalog","cursor":""}}
```

- The catalog returns `chat` and `memory` rows. Their opaque `id` is a per-selection share ID. Chat `text` is the title. The `head` fingerprint changes when visible message history changes, independently of the title revision. Memory `text` is the saved content.
- For a chat's messages, use its share ID as the stream name. Message rows contain `id`, `text`, `role`, `at` in milliseconds, `after` for order, `editable` and `rev`. Resolve predecessor links after assembling the page sequence. An edit to another message does not invalidate an unchanged text revision.
- Keep separate opaque cursors for each pair and stream. Commit rows and cursor together. On a dropped response, resend the last committed cursor. The receiver upserts by ID. A deletion marker contains `id` and `deleted: true`. A removed chat also retires its child stream.
- `reset: true` starts a replacement snapshot. Stage it separately and replace the old local view only after the last page. Continue with the returned cursor while `more` is true. A reset can follow a new stream or compaction of more than 512 deletion markers. The desktop retains revision fingerprints and markers, without a second transcript.
- Large rows arrive as `fragment` with `seq`, byte `offset`, total byte `length` and Base64 `data`. Reassemble UTF-8 JSON bytes per stream and sequence. A new sequence beginning at offset zero supersedes an unfinished row. Persist partial bytes with the cursor. Discard incomplete sequences when the stream completes or resets. Normal rows use direct JSON.
- Responses are capped at 11,500 bytes before sealing. The relay accepts envelopes up to 16,384 characters. Standard chunks use 7,500 raw bytes.

## Applying a change

```json
{
  "type": "personal_sync",
  "v": 1,
  "request": "sample-2",
  "body": {
    "op": "change",
    "change": {
      "id": "d6055af6-2921-4bec-a96f-4d64304e8896",
      "share": "889a09b1f14c4da68ff32224c70d77a0",
      "base": "ebb20b8cf78042ceb827c3bc7000a937",
      "edit": {"action":"replace","text":"Project reviews are on Fridays."}
    }
  }
}
```

Replace the sample identifiers with a fresh operation UUID, the selected share ID and the row's last observed revision. Retry an identical operation with the same UUID. The PC retains the latest 256 outcomes and up to 16 pending decisions per pairing.

| Target | Fields | Allowed actions |
| --- | --- | --- |
| Saved fact | share and fact revision | Replace the text or delete the fact |
| Chat | share and title revision | Replace the title or append plain user text |
| Editable message | share, message ID in `message` and message revision | Replace text or delete the message |

Append uses the operation UUID as its message ID. Independent appends can merge. A delete uses an explicit `{"action":"delete"}` without text. Text must be nonblank, with at most 8,192 UTF-8 bytes and a maximum of 256 characters for titles. The serialized request must also fit the relay. This version does not create unselected chats or memories, remotely delete a whole conversation, or edit rich messages.

Responses report `applied`, `conflict` or `kept_pc`. Retry the same operation after review to learn the decision, then pull the affected stream. For `busy` or `changed`, refresh and retry after the active turn or write finishes. Preserve the original base revision to avoid silently overriding an edit. A removed, archived or unshared target is `unavailable` and cannot be resurrected through an edit. `review_pending` and `review_full` require a local decision first. Other errors include invalid data, a read-only row, reused operation ID or a storage failure.

## Verification

Run `cargo test --locked --release -p gestu-app --bin gestu -- personal_sync --test-threads=1 --nocapture` in the Windows build environment. With 22 synthetic messages the encrypted Base64 responses measured 9,912 bytes initially, 340 bytes unchanged and 524 bytes for one short replacement. These measurements exclude the request, HTTP framing and any existing relay polling. The tests use a temporary encrypted conversation database, simulated phone requests and local encryption round trips. Live compatibility requires a future mobile client.
