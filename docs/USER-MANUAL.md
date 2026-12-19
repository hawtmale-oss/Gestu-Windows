# Gestu Desktop for Windows — User Manual

Welcome. This manual assumes you have never used an AI coding agent
before. It explains every term in plain words the first time it
appears, and it shows you how to do each thing in short numbered
steps.

If you only remember one idea, remember this one:

> **Gestu works on a safe copy of your folder. Your original folder
> only changes when you tap Keep.**

Everything else in this manual is detail around that idea.

---

## 1. Welcome — what Gestu is, in 30 seconds

Gestu Desktop is a Windows app that lets you ask an AI assistant —
a **model**, meaning the AI "brain" doing the job — to read and
change files in a folder on your computer, while you stay in
control of what actually lands in your folder.

You describe what you want in plain sentences. Gestu does the work
in a separate copy. You read what changed. You decide: keep it,
ask for changes, or throw it away.

### The one big idea: safe copies

A **worktree** (also called a **safe copy**) is a copy of your
project folder made for one job. Your original folder is untouched
until you choose Keep.

That single design choice gives you three safety properties:

1. **Nothing is lost by accident.** Until you approve, every
   change lives in the copy, not in your folder.
2. **You can compare before you commit.** Gestu shows you a
   **diff** — a file-by-file list of exactly what changed, in
   plain added/removed lines — before you decide anything.
3. **Jobs can run in parallel.** Each job gets its own copy and
   its own **branch** (a named line of saved versions of your
   project), so two jobs never collide.

### The three ways people use Gestu

- **Chat** — talk to the assistant, ask questions, draft text,
  read files. Good for thinking out loud.
- **Projects** — give Gestu a job in a folder ("fix the login
  test"), watch it work in a safe copy, then review and Keep.
- **Harness** — a workbench view for people who like to look at
  files and run commands themselves while the assistant works.

You do not need a fourth thing. Most days, Chat and Projects are
enough.

### Words you will meet constantly

**Job** (one piece of work), **preset** (the access level —
Safe, Standard, or Full access — a job runs under), **gate** (a
permission question; unanswered ones expire as "No"), **dispatch**
(starting a job), and **Keep** (approving a job's work into your
real folder). Full definitions: chapter 16.

---

## 2. Install & first launch

### Install Gestu

1. Download the installer file, `Gestu-<version>.msi`, from the
   page or message where you got it. An `.msi` file is the normal
   Windows installer package.
2. Double-click the `.msi` file.
3. Follow the installer's prompts. Gestu installs per user — for
   your Windows account only — and adds Start Menu (and desktop,
   if offered) shortcuts.
4. If Windows SmartScreen warns that it protected your PC: that
   warning appears when an installer is new or unsigned. Only
   choose **More info → Run anyway** if you downloaded the file
   from a source you trust. If you are unsure where the file came
   from, don't run it.

### Where Gestu keeps its data

Gestu stores its settings, chats, and project records in:

```text
%LOCALAPPDATA%\Gestu Data
```

That folder path means: your Windows user profile's local app
data folder, in a subfolder named `Gestu Data`. A few files
worth knowing about live there:

- `conversations.db` — your chats and job records.
- `mobile.port` — phone pairing details while the pairing window
  is open (chapter 11). Treat it as secret while pairing is open.
- `webhook.port` — the scheduled-trigger details (chapter 9).
- `debug.port` — the command-line token file (chapter 12).
  Never share this file: it grants full control of the running
  app.

If you ever need to move Gestu's data, you can set the
`GESTU_HOME` environment variable to a different folder before
launching; otherwise the folder above is used.

### First launch in Windows 3.0

Windows recommends **Run AI on this PC**. Choose a model folder or import
a GGUF file. Use **Check fit** before **Select**. The MSI includes a CPU
engine. Model weights are separate. A compatible GPU engine can be selected
in **Settings → Services & Local AI**.

**Use my API key** opens the provider list. Choose a service, enter its key
and model, then choose **Save Credentials**. Your provider bills you directly.
**Try Gestu Cloud** is optional. It connects on your first send.
Total Privacy blocks remote models. Updates preserve personal providers,
local models and privacy settings.

- **Plan my day** fills the composer. Send it and share your three priorities.
  After a timed plan, check the suggested local time and message. Only
  **Set check-in** creates a reminder. Enter a time yourself if no clear
  start was found. A reminder needs Gestu running for desktop delivery.
- **Remember** and **Reminder** start editable drafts. After a reply you can
  save a stated preference, open **Upcoming** or draft a request to extract
  action items from a PDF or text file. **Hide this suggestion** hides that
  type on this PC.
- **Your week with Gestu** uses this profile’s last seven calendar days.
  Select the strip for details. **Resume chat** reopens the most recently
  answered, unarchived chat in that period.

The one-time trial covers **five cloud replies** per Windows user on this
PC, shared across profiles. It never resets monthly. A failed connection
doesn't count. Voice chat uses the same replies. Scheduled tasks cannot use
the trial. When it ends, use a local model, a personal key or monthly Pro.

Monthly Pro (US$7.99) includes a cloud allowance. Pro Unlock (US$29.99 once)
doesn't add cloud replies. Both unlock advanced tools and unlimited scheduling.

### Optional setup wizard

You can reopen the optional setup wizard in Settings.
#### Step 1 — Welcome

1. Read the short introduction.
2. Choose how you will use Gestu: **Everyday** (calm chat, a
   Today focus panel, and voice) or **Workbench** (the full
   Harness view with files and commands).
3. Tap **Continue**.

Both choices are views, not locks. You can open the Harness
anytime, whichever you picked here.

#### Step 2 — Privacy

You pick a privacy boundary:

1. **Hybrid Local + Cloud** — use local tools and
   models alongside cloud providers whenever you choose.
2. **Total Privacy Mode** — zero outbound network traffic.
   Gestu restricts itself to models and tools running on this
   PC. Note: with Total Privacy on, Gestu cannot check for
   updates, fetch web pages, or use cloud models.
3. Optionally, turn on **Automatic update checks**. When on,
   Gestu quietly checks once a day for a new version and shows a
   badge when one is ready. A download always needs your tap —
   Gestu never downloads or installs behind your back. This is
   **off by default**; you opt in here or later in Settings.

Tap **Continue**.

#### Step 3 — Voice

Pick how replies should be read:

1. **Quiet Text Mode** (default) — replies appear as text. You
   can still tap the microphone button or press F9 anytime to
   talk.
2. **Read Replies Aloud** — Gestu speaks finished answers out
   loud using your Windows voice.

Either way, speech uses built-in Windows voices on your PC.
Tap **Continue**.

#### Step 4 — Models

A **model** is the AI brain. You pick how Gestu gets one:

1. **Local AI on this PC** (recommended) — run model files on your own PC.
   **GGUF** is a file format for local AI models. This works
   fully offline.
2. **Hybrid Local + Cloud** — mix local models
   with cloud services when you want them.
3. **Cloud AI / Bring Your Own Key** — connect a cloud service
   (called a **provider**) using your own **API key** — a secret
   code the service gives you so it knows you are paying.
   Starter choices shown include Gestu Pro, OpenAI, Anthropic,
   Gemini, DeepSeek, and OpenRouter. Picking one here only marks
   it as your starter; you paste the actual key later in
   Settings → Services & Local AI (chapter 3).

Choosing Total Privacy in step 2 forces the local route here,
because cloud models need the internet.

Tap **Continue**.

#### Step 5 — Ready

1. Check the summary: workspace style, privacy, voice, models.
2. Tap **Get Started**.

### Sensible defaults you start with

- The stored safety preset defaults to **Safe** until you choose
  otherwise (chapter 8 explains the presets). The new-job form
  in Projects shows the preset summaries right under the form,
  so you always see what you picked before starting.
- The Harness starts in **Read-Only** sandbox mode — a
  **sandbox** is a walled-off area where the assistant can look
  but not change things (chapter 10).
- Automatic update checks are **off** unless you opted in during
  Privacy or in Settings.

---

## 3. Models & providers

You need at least one working model before Chat or Projects can
do anything useful. This chapter covers the **Services &
Local AI** page in Settings.

**Vocabulary for this chapter:**

- **Provider** — a company/service that sells access to models,
  such as OpenAI or Anthropic. Gestu Pro is Gestu's own managed
  service.
- **API key** — the secret code a provider gives you. Gestu
  stores it on this PC.
- **Base URL** — the web address Gestu talks to for a provider.
  Most providers fill this in for you; you only edit it for
  custom or self-hosted services.
- **Fallback** — if the first provider fails, Gestu tries the
  next one in your list.

### Enable a provider and paste your key

1. Open **Settings** (Ctrl+,) → **Services & Local AI**.
2. Providers are grouped in cards. Expand the group for the
   service you want.
3. Turn the provider **on** (the enable switch on its card).
4. Paste your API key into the key field. The eye toggle shows
   or hides what you typed.
5. If your service uses a different address, edit the **Base
   URL** field. For standard providers, leave it as filled in.
6. Tap **Save** (or the save control on the card).
7. Tap **Fetch Models** to load the list of models that service
   offers, then pick the model you want in Chat's model picker.

Order matters: providers are tried in list order. Use the
up/down arrows on a card (**Provider order & fallback**) to move
a provider earlier or later. Disabling a provider removes it
from the rotation without deleting your key.

### Add another provider

1. On the Services page, tap **Add provider**.
2. Pick the service from the dropdown.
3. Paste its API key (and a custom Base URL only if the service
   told you to).
4. Tap **Fetch Models**, choose a model, save, and use the arrows
   to place it in your fallback order.

### Run models on your own PC (Local Models)

Local models run on your computer — no internet, no per-message
fees, and nothing leaves the machine. Three model file formats
are supported:

- **GGUF** — the common format for local models run by the
  built-in engine.
- **Basalt** — model packs (`.basalt` files) run by the Basalt
  engine.
- **SafeTensors** — folders of model files in the format used by
  open model sites such as Hugging Face.

To use them:

1. In **Services & Local AI**, find **Local Models**.
2. Add the folder that contains your model files (for example
   `E:\Models`). Models are used **in place** — Gestu reads them
   from that folder; it does not copy gigabytes of files.
3. Select **Check hardware** to see free RAM and GPU memory (VRAM)
   after the desktop reserve. Use **Check fit** beside a model to
   estimate how much it needs. Neither action loads a model.
4. Pick a model from the list when you start a chat or job.

Gestu checks again before starting a managed runner, including a
GGUF retry on the CPU. The reading is a snapshot. A model already
running uses memory until you unload it. If a start is blocked,
close unused apps or choose a smaller model. For GGUF you can also
try a suggested **Context Window Size** under **Local Engines**.
Gestu may lower the prompt cache for that launch. Your saved settings
stay unchanged.

GPU estimates currently require a single NVIDIA GPU visible through
`nvidia-smi`. GGUF can use CPU mode if there is enough RAM. Basalt and
SafeTensors need both readings. Custom runners can use more memory
than estimated. External servers manage their own memory.

**Local Engines** shows the latest memory reading for a managed
model. If RAM or VRAM stays low, Gestu unloads the model once it is
idle. An active reply can continue through low VRAM. Critically low
system RAM can stop a load or interrupt a reply. Gestu shows the
reason and leaves the request stopped. Free memory or choose a
smaller context before retrying. Selecting **Never** for the idle
timer keeps memory protection enabled.

### Bring your own CLI agent (Claude Code, Codex…)

If you already use a command-line coding agent, you can run it as a
Gestu chat model instead of switching apps:

1. Install the agent CLI and make sure it runs in a terminal (for
   example `claude` or `codex`).
2. In **Services & Local AI**, open **Add provider** and choose
   **Local CLI agent**.
3. In its **Custom Base URL** field, type the command Gestu should
   run, for example `claude -p {prompt}` or `codex exec {prompt}`.
   Save credentials.
4. Pick **Local CLI agent** in the chat model menu and chat as usual.

How it works: without `{prompt}`, Gestu writes the conversation to
the agent's stdin; with `{prompt}`, the conversation text is put
where the placeholder sits. The agent does its own file and command
work internally — Gestu's tools are not passed through — and its
printed answer becomes the reply. Stopping a reply also stops the
agent process. Jobs run by a CLI agent follow the same preset and
approval gates as any other job.

### Local Engines

The **Local Engines** section configures the programs that
actually run local models:

- **llama-server.exe (GGUF)** — the MSI includes a CPU engine. Select a
  GPU-capable executable here to use your graphics card. The bundled CPU
  engine always uses system memory.
- **Basalt / Adamant (basalt.exe)** — the engine for Basalt
  packs.
- **SafeTensors Runtime** — auto-detects runners such as
  mistralrs-server, vLLM, SGLang, or transformers, or lets you
  type a custom command. Standard Hugging Face folders (Llama,
  Qwen, Gemma, Mistral) run in place.

Most people never need to touch engine settings. If a local
model won't start, check here that the right engine was found.

### One important pointer: thinking effort

How hard a model "thinks" before answering is **not** set on
this page. It lives in **Chat**, in the model picker area under
the message box: the **Thinking** chip lets you choose how much
thinking effort to use. Settings → Services is only about
*which* providers and models exist.

---

## 4. Chat, every day

Chat is the home screen: a conversation with the assistant.
Messages you send become part of that conversation's history.

### Send a message

1. Click the message box at the bottom (the **composer**).
2. Type your message.
3. Press **Enter** to send, or tap the send button (↑).

### Coordinate agents and browse files

Open **Agents** in Chat to view workers in this conversation. Turn on
**Automatic delegation** to let Chat assign independent parts of complex
requests to workers. Each worker can add inference cost. Leave it off to
delegate by asking. Choose **Summarize results in Chat** to collect results.

Open **Files** and choose **Open folder**. Expand branches independently.
Select a file to preview it, then use **Full screen** and **Esc** to enter
and leave the focused view. **Folders** returns to the tree. Files larger
than 256 KB show a read-only excerpt.

### Mention files with @

Typing `@` followed by part of a file name suggests files from
the current workspace folder. Click a suggestion (or keep
typing) to insert it, like `@src/logger.rs`. This tells Gestu
exactly which file you mean, instead of making it guess.

### Attach files by dragging

1. Drag a file from File Explorer onto the Chat window and drop
   it on the composer.
2. Files become attachments on your next message.
3. Dragging a **folder** instead inserts an `@`-mention of that
   folder into your text.

You can also paste a copied image or file into the composer with
Ctrl+V to attach it.

### Steer while Gestu is replying

While a reply is streaming (arriving word by word), your message
box stays usable. This is called **steering**: redirecting the
reply mid-flight instead of waiting for it to finish.

1. Type your correction or extra instruction.
2. Press **Enter** — the app tells you "Enter steers the reply ·
   Esc stops" while streaming.
3. Your message is queued and **steering chips** appear above
   the composer showing what is queued. Tap a chip to load that
   message back into the box and edit it; tap the × on a chip to
   remove it before it is used.
4. Press **Esc** (or the stop button) to stop the reply instead.

### Ask a side question (side chat)

A **side chat** is a quick question pane. It borrows this chat
for context but never changes it — close it and nothing is
saved.

1. Press **Ctrl+;** to open or close the side chat.
2. Ask your quick question in the pane.
3. Close it when done. Your main conversation is untouched.

### Message actions

Messages offer small actions (copy, and similar) on hover/menus.
Use them to reuse text without retyping. If a reply goes wrong,
steer it (above) or simply send a clearer message — the
conversation keeps the full history either way.

### The model picker and Thinking chip

Under the message box you will find:

- The **model chip** — tap it to switch which model answers.
- The **Thinking chip** — tap it to choose thinking effort
  (Off / Default / Max, wording depends on the provider). More
  thinking usually means slower, more careful answers.
- A **local engine pill** when a local model is active.

### Keyboard shortcuts you'll use daily

Full table in chapter 17. The essentials:

| Keys | What it does |
|---|---|
| Enter | Send (or steer, while replying) |
| Esc | Stop a reply; close menus/help |
| F9 | Start or stop a voice conversation |
| Ctrl+K | Command palette (jump anywhere by typing) |
| Ctrl+; | Side chat |
| Ctrl+N | New conversation |
| Ctrl+. | Stop the current reply |
| `?` | Help (when you are not typing in a box) |

---

## 5. Voice conversations

**Voice** starts a conversation. The paperclip’s neighboring microphone
starts dictation and leaves the words in the message field for you to review.

### Hands-free voice conversation (F9)

1. Choose the chat service on Home. A cloud provider receives text. For a fully
   local conversation, select an on-device model and enable Total Privacy.
2. Open **Settings → Voice & Audio**. Select **Jenny** or use **Install Jenny**
   if needed. The portable Jenny preview includes the models. On a standard
   build, installation downloads about 301 MB. It requires a connection
   and is disabled under Total Privacy. You can also choose a Windows voice.
3. Choose **Voice** in the composer or press **F9**. Wait for **Listening**, speak in English
   and pause. When the local speech pack is active, Gestu revisits recent
   audio as you speak. The live words can change. The voice agent receives the
   finished transcript. With the conversational agent off, the transcript
   goes directly to your chat service.
4. Gestu pauses the microphone while it answers and reads the reply.
   Wait for **Listening** before speaking again.
5. Say **stop listening** during a listening turn, click **End**, or press
   **F9** again. The emergency stop during playback is **F9**. Leaving
   Chat, changing conversations or changing the service ends voice chat.

Jenny uses Sherpa-ONNX on your PC. Zipformer produces partial text and
detects pauses. Your selected offline recognizer checks the final transcript,
splitting longer recordings into chunks as needed. The audio stays in memory
and the sent text becomes part of the chat. Short, distinct turns work
best. After repeated silence, the microphone session ends.

### Choose a voice model and persona

In **Settings → Local AI**, choose **Download from Hugging Face** for a
public, single-file GGUF. **Load voice** and **Load chat** switch between
local models. Only one can run at a time. Cloud chat works alongside local
voice. **Unload all** leaves both local models off across restarts until you
choose one again. Local scheduled tasks wait while local chat is paused.

In **Settings → Local AI → Voice agent model**, click **Choose local model**.
Click **Use for voice** next to a model or **Browse for GGUF…** to choose a
file on this PC. Wait for **Ready**. The model stays in memory for voice
conversations and spoken summaries. Your chat model still handles tasks
you ask Gestu to carry out. If it uses a cloud provider, task instructions
can leave the PC. Select **Use automatic** to release the dedicated model.

Choose **Edit persona** to describe how Gestu should respond. For example,
“Keep replies brief and repeat my chosen option before sending work.”
Click **Save persona**. The change applies to the next voice reply and
leaves your chat instructions intact.

### Read recent replies on the desktop

The ticker expands during long replies. Scroll to read more or click
**−** to tuck the text away early. After playback, the older exchange
fades first. Hover over the status bar to read the last two exchanges
again. Hold **Ctrl** while scrolling to adjust opacity. For a private
display, enable **Settings → Voice & Audio → Desktop ticker & control
glow → Status only**. Hovering then keeps the words hidden.

Click the ticker to keep it open. **History** shows up to 120 recent
messages from this chat and the current voice session. Use the wheel or
arrows to move through them. **Jump to latest** returns to new messages.
Ending voice clears the voice session. Chat messages remain available.

**Files** groups the outputs recorded by this chat by folder. Click a
folder to expand or collapse it. Click a file to select it in Explorer.
The list reflects what Gestu recorded when it created the files. Changes
made in other applications may leave an old entry. Click the header or
**×** to close the panel. Drag to reposition the ticker.

During a file search, Chat and the unpinned ticker show the elapsed time
and number of files checked. For PowerShell, the counter measures output
received. A command may stay quiet while working. Large results can be
searched or read in pages using **read_result**. Gestu captures up to
8 MiB of standard output and 1 MiB of errors per command. Above these
limits, ask for a smaller range of the source file.

### Optional wake word on Windows

Choose a chat model first. With the Jenny pack installed, open **Settings → Voice & Audio → Start with Hey Gestu**. This starts a session with the microphone on. The local English recognizer runs during standby and playback. The session ends when you leave Chat or close Gestu. It never starts automatically when you open the app.

- Say **Hey Gestu** on its own and wait for **Listening**. Speak your request, then pause. The selected service receives the final text.
- Say **Stop talking** to interrupt a spoken reply and return to listening.
- Say **Go to sleep** to wait for the wake word. The microphone stays on. Repeated silence during a listening turn also returns to standby.
- Say **Stop listening**, press **F9** or click **End** to turn off the microphone.

If the room is noisy or the speakers are loud, try headphones. Use **F9** if a command is missed.

### Voice settings

**Preview Jenny** plays a sample. **Read Replies Aloud** also reads answers
to typed messages. **Speech Speed** applies to both engines. The pitch
control is available for Windows voices. If the microphone is unavailable,
check the default input device and Windows microphone permissions.

---
## 6. Projects & jobs

Projects is where Gestu does work on a folder — safely. The
screen's own teaching sentence says it best: "Projects are
folders Gestu works in. Pick a folder to start — Gestu makes a
safe copy for each job, so your original only changes when you
choose Keep."

### Pick a folder

1. Open **Projects** (Ctrl+7).
2. Tap **Pick a folder** and choose the project folder on your
   PC. Gestu records it as a **project**: a folder plus every
   job started in it.
3. Projects with a Git repository (Git is the version-control
   system these folders usually use) get the full safe-copy
   treatment below.

### Start your first job, step by step

1. With the project selected, find the new-job form at the
   bottom: the box that says "What would you like done?"
2. Describe the job in plain sentences. Be specific: name the
   file, the bug, or the change you want.
3. Pick an access level (preset) — see below. The form shows
   that preset's summary underneath, so read it before starting.
4. Tap **Start job**.

What happens next:

1. Gestu creates a **worktree** — a safe copy of your folder on
   its own **branch** (a named line of saved versions). The copy
   lives inside your project folder, in a `.gestu-worktrees`
   subfolder.
2. The job runs in that copy.
3. When it finishes, the job waits for you under **Needs
   review**. Nothing has touched your original folder.

### The three presets (access levels)

A **preset** is the access level a job runs under. The exact
summaries Gestu shows you are:

- **Safe** — "Look and suggest only — never changes your files."
  The job can read and suggest, but cannot edit files, run
  commands, or use the internet.
- **Standard** — "Edits only in the folder you picked, and asks
  before running commands, using the internet, or spending
  more." This is the everyday choice.
- **Full access** — "Can do anything — only pick this if you
  understand the risks." Commands, internet, and edits outside
  the picked folder all proceed without asking.

Chapter 8 puts these side by side in a table, including what
happens for scheduled (unattended) jobs.

### Job statuses, in plain words

| Status | Meaning |
|---|---|
| Queued | Waiting to start |
| Running | Working right now in its safe copy |
| Awaiting review | Finished; waiting for you under Needs review |
| Changes requested | You asked for changes; a follow-up job is running |
| Done | Kept (saved into your folder on a branch) |
| Failed | Stopped because of an error or timeout |
| Cancelled | Stopped by you, or discarded with Undo |

### Stop a running job

1. Open the running job in Projects.
2. Tap **Stop job**. It stops promptly — there is no permission
   question for stopping, just like stopping a chat reply.

### Hide finished jobs

The **Finished** toggle above the job list hides finished jobs
so the list shows only work still needing you. When everything
is finished and hidden, Gestu shows "No current jobs."

---

## 7. Reviewing work

When a job finishes, it waits in Projects under **Needs review**.
Open it to see exactly what Gestu did before anything is kept.

### Read the diff

A **diff** is the list of changes, file by file, in plain lines:
lines that were added, lines that were removed, and context
around them. New files and deleted files are marked; binary
files (images, compiled files) are labelled "Binary file"
instead of showing gibberish.

### Leave notes on specific lines

1. Tap **Add note** on the line you want to discuss.
2. Type what should change there ("What should change here?").
3. Save the note. You can leave several notes on different
   lines and files.

### Ask for changes

1. Leave one or more notes (above), then tap **Ask for changes**.
2. Gestu sends your notes to the assistant as a follow-up job in
   the **same safe copy and same conversation**, so it continues
   where it left off instead of starting over.
3. The old job is marked "Changes requested" once the follow-up
   starts; the follow-up lands back in Needs review when done.

You can also just type free instructions when asking — the notes
are delivered as a plain list of requested changes.

### Keep changes (the big button)

**Keep changes** asks for your confirmation first ("Keep changes
in \<folder\>? Gestu will save them to your project."). If you
confirm:

1. Gestu saves all the job copy's changes as a **commit** — a
   saved snapshot in version control history, labelled with the
   job title — on the job's branch.
2. Gestu then tries a **fast-forward merge**: if your original
   folder's branch can simply move forward to include the job's
   commits (no conflicting edits on your side), it does so. Your
   folder now contains the work.
3. The job becomes **Done** either way once the commit succeeds.

If the merge is skipped, Gestu tells you in plain words. The
possible reasons are:

- **"Your original folder has unsaved changes."** — You edited
  files in the real folder since the job started. Save or set
  those aside, then merge the job branch manually with your Git
  tools.
- **"Your folder moved on since this job started (or has
  conflicts)."** — The job branch and your folder diverged (for
  example you committed other work meanwhile), so a simple
  fast-forward is not possible.
- **"Your original folder has no branch checked out."** — Your
  folder is not currently on any branch.

In every skip case the message reassures you: "Changes are saved
in the job copy… Your work is safe — open the job branch in your
folder's Git tools to merge it manually." Nothing is lost; only
the automatic step was skipped. There is no other auto-merge:
Gestu never merges diverged work for you.

If there are no changes to keep, Gestu says so plainly:
"There are no changes to keep."

### Undo…

**Undo…** asks "Discard all changes in the safe copy?" first. If
you confirm, Gestu discards every **uncommitted** change in the
job copy and marks the job Cancelled. Note the limit honestly:
Undo throws away work that has not been committed yet. Work you
already Kept lives in your folder's history — undoing that is a
job for your Git tools, not this button.

### Push and Create PR

After a job is Kept, two publish buttons appear:

1. **Push** — uploads the job's branch to the remote (the shared
   copy of your repository, usually on GitHub). Gestu asks for
   confirmation first ("Publish changes to GitHub?") and shows
   the branch name. Pushing twice is harmless: Gestu answers
   "Already pushed."
2. **Create PR** — opens a **pull request** (a PR: a formal
   proposal on GitHub to merge your branch into the main code,
   where teammates can review it). Requirements:
   - The job must be **pushed first** ("Push first, then open a
     pull request.").
   - The folder's remote must be on GitHub, and the **GitHub
     CLI** — a command-line tool named `gh` — must be installed
     and signed in on this PC. Gestu runs `gh` for you; if it is
     missing or not signed in, PR creation fails with "Pull
     request creation failed. Please try again." Install `gh`
     from GitHub's site, sign in with `gh auth login`, and try
     again.
   - A job can have only one PR: "This job already has a pull
     request."
   - The button is labelled **Pushed** once the branch is up.

Push and PR both ask your confirmation first, like Keep.

---

## 8. Approvals & safety

A **gate** is a permission question Gestu asks before something
bigger happens. Five gates exist. You will mostly meet the
action gate; the others appear when relevant.

### The five gates, in plain words

| Gate | Plain label | What it asks |
|---|---|---|
| Action | Permission needed | "May I do this?" — run a command, change a file, use the internet, spend more, keep changes, push, and similar actions |
| Root | Elevated permission | "May I do this with administrator-level access?" (only when elevated access is enabled in Settings) |
| Memory | Remember this? | "May I save this as a memory?" — approving a *remember* request saves it; approving a *forget* request deletes stored memory. Denying is always the safe choice |
| Plan | Plan approval | "Here is the plan (numbered steps) — may I follow it?" Approving allows that plan once; it does not grant standing permission |
| Soul | Update persona? | "May I update how I behave (my persona)?" — the assistant's standing instructions about itself |

### Where answers happen: Approve Center vs Chat banners

- **In Chat**, gates appear as banners inside the conversation.
  If more than one request is waiting on the same gate, the
  banner shows a depth suffix such as "(+2 more waiting)" so you
  know the queue is deeper than the front item.
- **Everywhere else** (Projects, Harness, Settings, background
  scheduled work), a global **Approve Center** headed "Needs
  your answer" lists every queued request with Approve / Deny
  buttons. You can answer any item, not just the first.

Two rules protect you:

- **Esc never dismisses an approval.** A request resolves only
  when you Approve/Deny (or on your phone / via the CLI) — or
  when it times out.
- **Timeouts deny.** An unanswered request expires after 2
  minutes and is treated as "No" (fail-closed). Nothing proceeds
  because you walked away.

### Presets compared (one table)

"Without asking" below means the job may proceed silently.
"Asks first" means a gate appears.

| | Safe | Standard | Full access |
|---|---|---|---|
| Edit files | Never | Yes, in the picked folder / safe copy | Yes, anywhere |
| Run commands (shell) | Never | Asks first | Yes, without asking |
| Internet / spend more | Never | Asks first | Yes, without asking |
| Runs unattended (scheduled) | No file changes, ever | File edits in the picked folder only; commands & internet stay blocked | Yes |

Standard's "asks first" is the heart of the design: the everyday
preset never silently runs a command, touches the network, or
spends more money.

### The Full Access Mode toggle (different from the preset)

Settings → **General** contains a separate **Full Access Mode**
switch (not to be confused with the per-job Full access preset).
A preset is chosen per job; this switch is a global app setting.
When it is on, Gestu warns you in red:

> "CAUTION: Full Access Mode is ACTIVE. Destructive file, shell,
> and desktop tools execute without asking."

— and notes that "All destructive confirmation gates are
currently bypassed." Leave it off unless you fully understand
what you are giving up; turn it back off when the risky work is
done.

### The Read-Only sandbox (Harness)

The Harness (chapter 10) has its own three sandbox modes;
**Read-Only** is the first-run default. In Read-Only, the
assistant can look but cannot apply file patches, mutating
commands are blocked, and the Files preview refuses saves with
"Read-Only sandbox: switch to Workspace or Full Access to edit
files." Your sandbox choice is remembered between launches.

### Nested jobs: depth at most 1

A job may start one helper job inside itself (depth 1). Inside
that helper, starting further jobs is refused, whatever the
preset — even Full access. This keeps runaway chains of jobs
from ever forming: help can help once, and no deeper.

---

## 9. Scheduling & webhooks

Scheduling runs jobs on a timetable with nobody watching. That
is why the preset rules tighten when unattended (chapter 8).

### Create a scheduled job

1. Open **Projects**, select the project.
2. Scroll to the **Scheduled** section (under the job list).
3. In the form, write what should happen ("What should happen?").
4. Choose when it runs (the **Runs** choices):
   - **Every day** — once a day.
   - **Weekdays** — Monday to Friday.
   - **Weekly** — pick one weekday (Mon–Sun chips).
5. Set the time in 24-hour format, like `09:00`. Gestu rejects
   other formats with "Use 24-hour time like 09:30."
6. Pick a preset chip (Safe / Standard / Full access — the same
   summaries as chapter 6). Remember the unattended column of
   the chapter 8 table: Safe never changes files; Standard may
   edit files in the folder but never silently runs commands or
   uses the internet; Full access can do anything.
7. Tap **Schedule**.

### Edit or delete a scheduled job

- Each scheduled row has **Edit** and a delete control.
- **Edit** loads the row back into the form; change anything and
  tap **Save changes**. **Cancel edit** exits without saving.
- **Delete** is immediate — there is no confirmation and no
  undo. Losing a schedule costs nothing but the schedule itself.

### Webhooks: trigger a job from your own scripts

A **webhook** is a small "knock on the door" over the network
that starts a job when your script sends it. Gestu listens only
on this PC (loopback — the address `127.0.0.1`, which only
programs on this machine can reach).

Setup:

1. While Gestu is running, look in the data folder
   (`%LOCALAPPDATA%\Gestu Data`) for **`webhook.port`**. It
   contains two lines: `PORT=<number>` and `TOKEN=<secret>`.
   The token is a secret — treat the file like a password.
2. Your script sends an HTTP POST to
   `http://127.0.0.1:<PORT>/trigger/<TOKEN>` with a JSON body:

   ```json
   {
     "project_id": "the-project-id",
     "prompt": "Fix the failing login test",
     "title": "Optional friendly title",
     "preset": "standard"
   }
   ```

   `project_id` and `prompt` are required. `preset` accepts
   `safe`, `standard`, or `full_access` (same unattended rules
   as scheduled jobs). Wrong token, wrong path, or wrong method
   all get the same flat "not found" reply — the listener does
   not leak which part was wrong.

3. A successful trigger replies `202` with the new job's id
   (`{"task_id": "…"}`). A rejected trigger replies `400` with a
   plain-language error you can show the user verbatim.

### The run ledger

Every scheduled and webhook run is written to a **ledger** — a
record book of what ran, when, and how it ended. Webhook runs
are recorded as manual runs (they were manually triggered, not
timetabled), including failures. You can review these records
in the Ledger area, so unattended work is never invisible.

---

## 10. The Harness (the workbench view)

The **Harness** is Gestu's workbench: an agent pane, a
PowerShell pane, and a file preview, for people who like to see
— and poke — the machinery while work happens. Open it with
Ctrl+4. Nothing here replaces Projects; it is the same
assistant, seen from closer up.

### The three tabs

- **Agent** — chat with the assistant about the workspace,
  including slash commands (below) and plan mode.
- **PowerShell** — run PowerShell commands (Windows' scripting
  shell) in the workspace folder. Commands run in a persistent
  PowerShell session tied to the folder. It is a command runner,
  not a full interactive terminal: programs that demand
  interactive prompts (interactive logins, text editors) are not
  usable — run commands that take their input up front.
- **Files** (File Preview) — look at files, and edit them when
  the sandbox allows (below).

### Split view and the drag divider

1. Tap **Split** in the Agent tab to show Agent and Files side
   by side.
2. Drag the divider between them: dragging right makes the
   Agent pane wider; dragging left makes the preview wider.
   The preview width is kept between 220 and 640 pixels.
3. Tap **Split: ON** again to turn split view off.

### Follow mode

Tap **Follow** (it shows "Follow: ON" when active) and the file
preview jumps to each file the assistant touches, as it touches
it. Watching follow mode is the fastest way to understand what a
long job is doing.

### Plan mode and plan approvals

1. Toggle plan mode with `/plan` (or `/plan on` / `/plan off`).
2. While it is on, your prompts are prefixed so the assistant
   outlines steps before editing anything.
3. The assistant can formally submit its plan with its
   `submit_plan` tool. That raises a **plan gate** (chapter 8,
   "Plan approval") showing the numbered steps. Approve to let
   it proceed once, or Deny to cancel the plan.

### Editable preview and Save gating

1. Open a file in the Files tab and type to edit it. The Save
   button is enabled only when you have unsaved edits.
2. Saving is gated — three checks happen, in order:
   - **Sandbox check.** In Read-Only mode the save is refused:
     "Read-Only sandbox: switch to Workspace or Full Access to
     edit files."
   - **Size check.** Files larger than 256 KB cannot be saved
     here: "File is too large to save here."
   - **Permission check.** Gestu asks "Save changes to this
     file?" — deny and nothing changes.
3. Paths are also checked to stay inside the workspace folder,
   both before and after the permission prompt, so a save can
   never be redirected outside your workspace.

### Sandbox modes and persistence

The sandbox dropdown (shown as "Sandbox: …" in the Harness)
offers:

- **Read-Only** — look, don't touch. Patches and mutating
  commands are blocked, preview saves refused. This is the
  first-run default.
- **Workspace** (Workspace Write) — edits and commands allowed
  inside the workspace, still gated as usual.
- **Full Access** — no sandbox wall; the normal gates and your
  presets still apply.

Your choice is saved and restored on the next launch.

### Slash commands (typed in the Agent tab)

| Command | What it does |
|---|---|
| `/goal <objective>` | Set the workspace goal (type `/goal` alone to see it) |
| `/plan [on\|off]` | Toggle plan mode |
| `/todos [add <task>]` | View or add checklist items |
| `/jobs` | List background PowerShell jobs |
| `/jobs kill <id>` | Stop one background job |
| `/clear` | Clear the Harness transcript |
| `/help` | Show this list in the tab |

Anything that is not a slash command is sent to the assistant
as a normal prompt.

### Background jobs

Long PowerShell commands can run as background jobs. `/jobs`
lists them (running, or their exit code); `/jobs kill <id>`
stops one. Stopping a job you cannot identify is safe — Gestu
answers "had already exited" rather than guessing.

---

## 11. Pairing your phone

Pairing lets the Gestu phone app see items that **need you**
(pending approvals and jobs awaiting review) and answer
approvals away from your desk. Windows generates the code and the phone
accepts it. Use the relay for Project Manager task actions or to view and
continue a selected desktop conversation on your phone. The conversation
stays on the PC. The devices keep separate chat and personal memory stores.

Keep Gestu running on the PC. Open the paired phone app to refresh pending work. Pairing by itself does not transfer your personal chat or memory database.

### Chat & memory sync on Windows 3.0.2

Android 3.0 can pair today. Personal sync requires a compatible phone release. **Waiting for a compatible phone** means your choices are saved locally and the phone has yet to request sync.

1. In **Settings → Developer & Diagnostics**, use **Pair via relay**. Enter the code in the phone app. If the current phone is already paired through the relay, keep that pairing.
2. Under **Chat & memory sync**, enable sharing for that phone. Select individual **Chats** and **Saved memories**. You can choose up to 64 items in total. Each new pairing starts with nothing shared.
3. The phone requests changes and fetches chat messages on demand. This feature excludes daily logs, attachments, reasoning, tool results and pinned notes. A selected message can still contain personal details you typed or pasted.
4. Windows applies matching phone edits and deletions automatically. For a conflict, compare **On this PC** and **From phone**. Choose **Keep PC version**, **Use phone version** or **Accept deletion**. Messages received through sync go into history without running the assistant.
5. Deselect an item to stop sharing it. Switch off sync to clear the selection and pending conflicts. Total Privacy pauses this feature. A copy already held by another device may remain there.

The selections apply to personal sync. Existing Project Manager actions, approvals and remote access to desktop conversations have their own behavior. Revoke the phone to end the pairing.

### Option A — On my network (LAN pairing)

A **LAN** is your home/office network — the computers and phone
on the same Wi-Fi/router. This path uses plain HTTP on that
trusted network. On an untrusted network, use Tailscale or a
VPN (a private tunnel over the internet) instead.

1. On the desktop: **Settings → Developer & Diagnostics →
   Pair phone**.
2. Gestu shows an **IP address + port** and a **6-digit code**.
   The code is valid for **3 minutes** and allows **5 attempts**
   — wrong codes burn an attempt, and the window closes at zero.
   While the window is open, the details are also written to
   `mobile.port` in the data folder; treat that file as secret.
3. The listener (the part of Gestu waiting for the phone) only
   opens when you press **Pair phone**. If the window expires
   unused, it **closes itself**. After a successful pairing it
   stays up to serve your phone.
4. On the phone: open the Gestu app → **Pair with computer** →
   **On my network**, enter the address and code, and submit
   (the phone sends the code plus its device name).
5. The desktop answers with a **token** — a secret code, shown
   once. The phone stores it in the phone's secure storage. The
   desktop stores only a fingerprint (hash) of it, never the
   token itself.
6. Tokens expire **90 days** after pairing. After that, pair
   again. (Devices paired by very old versions may have no
   expiry recorded; new pairings always get the 90 days.)

### Option B — Relay pairing (phone anywhere)

The **relay** is a middleman server (`api.gestu.ca`) that passes
sealed envelopes between phone and desktop when they are not on
the same network. "Sealed" means encrypted end-to-end: the relay
never sees your codes, secrets, or message contents — it stores
only fingerprints and cannot read what passes through. It can,
however, see metadata such as *that* mailboxes exist and their
sizes/timing; be honest with yourself about that limit.

1. On the desktop: **Settings → Developer → Pair phone**, choose
   the relay option. Gestu shows a **6-digit code**. Only a
   fingerprint of the code leaves your PC; the code record
   expires after **5 minutes**.
2. On the phone: **Pair with computer** → relay option. Enter
   the code. The phone fetches the desktop's public key, seals
   its secret to that key, and hands the sealed envelope to the
   relay.
3. The desktop checks for the completed pairing every few
   seconds, opens the envelope, and stores the pairing.
4. Keep Gestu running on the PC. Windows 3.0.3 checks the relay every
   two seconds during active use. As the phone goes quiet, checks
   slow to 15 seconds, five minutes and finally 30 minutes. A new
   approval on the PC wakes the relay. Total Privacy pauses checks.

A phone request or bot job can wait up to 30 minutes on an idle PC.
The phone may time out first. In **Settings → Developer & Diagnostics
→ Pair phone**, choose **Check now** to wake checks from the PC. If
you need quick replies while away, turn on **Keep relay responsive**
for that phone before leaving. This uses more data.

### Answering approvals from the phone

1. Open the phone app — the "needs you" count shows pending
   approvals plus jobs awaiting review.
2. Open an item and tap **Approve** or **Deny**.
3. The answer travels back (LAN directly, or sealed via the
   relay) and resolves the same gate on the desktop — the same
   ledger entries are written as if you had tapped in the app.
   There is no separate, weaker trust path for the phone.

### Unpair and revoke

- **On the phone:** remove the computer from the phone app's
  pairing screen. The phone forgets its token.
- **On the desktop:** Settings → Developer & Diagnostics →
  paired devices list → **Revoke**. For LAN devices the token
  dies immediately. For relay devices, Gestu also revokes
  **server-side**: it tells the relay to delete the device
  record, so the phone cannot reconnect even if it still holds
  its secret. Symmetrically, if the relay reports the device was
  revoked server-side, the desktop forgets the pairing locally
  and stops polling.
- If the phone gets a "401" error (unauthorized), its token is
  gone or expired: pair again.

### Security notes, plainly

- LAN pairing is plain HTTP: anyone on that network who could
  observe the traffic could learn things. Use it on networks you
  trust, or wrap it in Tailscale/VPN.
- The relay path is end-to-end sealed — the relay operator
  cannot read codes, secrets, or approvals — but metadata
  (existence, size, timing) is visible to it.
- Your desktop only listens on the network after you press
  **Pair phone**, and the listener closes itself if the pairing
  window lapses unused.
- Never share `mobile.port`, `webhook.port`, or `debug.port`
  while they are live. They are the keys to your running app.

### Project Manager from your phone

Open **Activity** in the phone app, then the **Project Manager** tab.
This is your desktop's project manager, driven from your pocket
(relay pairing only — a LAN pairing shows a short note instead):

- **Conversation picker (top bar).** A dropdown at the top of the
  window chooses which desktop conversation the chat reads and
  writes. The default is the dedicated **Project Manager** thread;
  pick any other desktop chat and your messages continue *that*
  thread instead of starting a new one. Every message carries its
  date and time.
- **Start and watch jobs.** Describe a job, pick the project, tap
  **Start job**. Jobs run on the local on-device model when one is
  loaded. Each card shows its status, its date and time, and the
  job's own last words — its summary, or the roadblock it stopped
  at (for example "no write tool under the Safe preset").
- **Override roadblocks.** When a job stops, use **Retry with
  write access** to re-run it under the Standard preset, **Edit
  prompt** to load its words back into the composer, **Cancel job**
  while it runs, and **Keep changes** / **Discard changes** when it
  finishes awaiting review.
- **Finished decisions.** Kept/discarded/cancelled jobs leave the
  Jobs list and appear under **Finished decisions** in the phone's
  Activity window. The **Clear** button in the Jobs header (and
  Activity's Clear all) dismisses them from both places.
- **Turbo mode.** The On/Off toggle switches the desktop's Full
  Access + Full preset together — the same state as the Settings
  switch and the **Turbo** chip beside the tok/s readout in the
  desktop compose bar. Approvals are then auto-approved, but
  snapshot, chat, and job updates keep flowing to the phone.
- **Audit trail.** Everything the phone does — approvals, job
  starts and retries, keep/discard/cancel, Turbo flips — is
  recorded as a `[Phone] …` note in the desktop's Phone Project
  Manager conversation, so both sides tell the same story.
- **Files.** Right-click any listed or created file (review diff
  rows, harness files, chat file cards) to reveal it in Windows
  Explorer.

If the phone ever says "too many messages", the relay's hourly
quota is spent — the app backs off automatically; tap **Refresh**
to retry right away.

---

## 12. The command line (`gestu-cli`)

`gestu-cli` lets a script — or another AI agent you trust —
operate a **running** Gestu Desktop: list projects and jobs,
start jobs, check who needs an answer, answer approvals, and
switch screens. It uses the same bridge the app exposes
internally; there is no second, hidden control path.

### Prerequisites

1. Gestu Desktop must be **running**, started with the
   `--debug-server` flag (it listens only on this PC,
   loopback).
2. The CLI reads a bearer token from `<data folder>/debug.port`
   (the `PORT=` / `TOKEN=` lines). That folder is
   `%LOCALAPPDATA%\Gestu Data` unless `GESTU_HOME` points
   elsewhere. **Never print, commit, or share the token** — it
   authenticates full control of the running app.

### Commands

| Command | What it does |
|---|---|
| `gestu-cli status` | Is Gestu running, and basic facts |
| `gestu-cli projects` | List projects |
| `gestu-cli tasks <project_id>` | List a project's jobs |
| `gestu-cli needs-you` | Who is waiting on you (read-only) |
| `gestu-cli dispatch <project_id> <prompt…> [--title T] [--preset safe\|standard\|full_access]` | Start a job |
| `gestu-cli approve <gate> <id> yes\|no` | Answer a permission prompt |
| `gestu-cli goto <route>` | Switch the app's screen |

Add `--json` anywhere for the raw machine-readable output
instead of the readable tables.

Examples:

```text
gestu-cli needs-you --json
gestu-cli dispatch abc123 Fix the failing login test --preset standard
gestu-cli approve action 42 yes
```

### Safety rules (binding)

- A dispatch runs under a **preset**: `safe` (look/suggest
  only), `standard` (edits only in the project's safe copy, asks
  before commands/internet/extra spend), `full_access` (only
  when the user understands the risks). Never raise a job's
  preset above what the user asked for.
- `approve` answers a real permission prompt in the app. Only
  approve when the user explicitly instructed it for that
  specific request. When unsure, run `needs-you`, summarize,
  and ask.
- Gates are `action`, `root`, `memory`, `plan`, `soul`. Denying
  a memory request is always safe (dismiss); approving a forget
  request deletes stored memory — treat with care.
- `needs-you` is read-only and safe to poll.

Errors come back as plain-language messages suitable to relay
to the user word for word.

---

## 13. Settings tour

Settings (Ctrl+,) is organised as a rail of nine sections on
the left. You can collapse the rail with its chevron, and
search Settings from the box at the top of the rail. Each
section below lists what it holds and the controls that matter
most.

### General — "Folders, privacy, startup & backup"

Shared folders Gestu may work in, the privacy display choices,
the global **Full Access Mode** switch with its red CAUTION
warning (chapter 8), Windows startup behaviour, and
**backup export/import**:

- **Encrypted backup (.gss1)** — export/import protected by a
  passphrase you type. Wrote-down-or-lost passphrases mean
  unrecoverable backups: Gestu cannot reset it for you. Choose
  sections to include, then export.
- **Plaintext JSON backup** — convenient, but **unencrypted**:
  it contains raw API keys if Services is selected. Gestu warns
  you on screen; prefer `.gss1` for anything containing keys.
- Import asks for the passphrase first for `.gss1` files.

### Theme & Canvas — "Realms, scale, custom hex"

Appearance: 17 colour realms (themes), interface scale, and
custom colours by hex code (a hex code is a `#RRGGBB` colour
value). Purely cosmetic; nothing functional hides here.

### Services & Local AI — "Providers, GGUF, Basalt & SafeTensors"

Chapter 3 covers this in full: provider cards with enable
order/fallback, **Add provider**, API keys, custom Base URL,
**Fetch Models**, Local Models folders, **Local Engines**, and
the **Gestu Pro** card (sign-in / licence activation — see
chapter 15 if activation fails).

### Agent, Soul & Memory — "Persona, memory & heartbeat"

The assistant's persona (**Soul** — its standing instructions
about how to behave), stored **memories** (things it remembers
about you, subject to the memory gate in chapter 8), heartbeat
behaviour (periodic check-ins), and scheduled/internal tasks.
Review memories here before trusting them; forget requests go
through the memory gate.

Under **Persistent Memory & Daily Log**, choose **Delete** on the saved fact or daily entry you want to remove, then **Confirm delete**. **Cancel** keeps it. This changes the selected record on this PC. Other entries from that day and the original chat stay intact. You can manage both lists on Free and Pro.

### Voice & Audio — Voice chat, Jenny and dictation

Chapter 5 covers this: **Read Replies Aloud** toggle, voices
dropdown, **Speech Speed** and **Speech Pitch** sliders, Test
Speak / Stop, and the dictation (microphone) test.

### Tools & Permissions — "Admin elevation, gates & switches"

Safety machinery: whether tools may ask for administrator
elevation (the root gate), gate behaviour such as confirming
destructive actions, and permission switches. The table in
chapter 8 is the mental model; this page is where the plumbing
lives. If an approval seems to block work forever, check here
whether the relevant gate or confirmation is switched on.

### Integrations — "Email IMAP/SMTP & MCP servers"

External connections:

- **Email accounts** (IMAP/SMTP are the standard email
  protocols) — add accounts Gestu can read/send through.
- **MCP servers** — **MCP** (Model Context Protocol) is a
  standard way for outside tools to offer capabilities to the
  assistant. Add servers over HTTP or as local programs (stdio),
  or **Import from Claude Desktop** to bring an existing config
  in (duplicates are skipped).

### Skills — "Installed SKILL.md workflows"

A **skill** is a saved, reusable workflow in a `SKILL.md` file
(markdown instructions). Installed skills appear here; you can
install more from a file. Skills are just files you control —
there is no plugin marketplace in Gestu.

### Developer & Diagnostics — "Telemetry, updates, logs & setup"

- **App updates** — manual check button, the automatic-check
  toggle, download/install controls (chapter 14). The toggle
  matches the setup wizard's Privacy-step choice and defaults
  to off. In **Total Privacy Mode**, update checks are blocked
  entirely ("Update check blocked by Total Privacy Mode").
- **Phone pairing** — Pair phone and the paired-devices list
  with Revoke (chapter 11).
- **Diagnostics** — view and export logs when something goes
  wrong; usage/telemetry views live here too.

---

## 14. Updating Gestu

Starting in 3.2.1, Gestu checks the Windows update feed at
`dl.gestu.ca` on Cloudflare R2. Versions through 3.2.0 check GitHub.
Install a newer MSI once to switch channels. Updates only move forward.

### Check now

1. Settings → **Developer & Diagnostics** → App Updates card.
2. Tap the check button ("Checking gestu.ca…" while it
   runs).
3. Results read plainly, for example **"Update available:
   v⟨version⟩"**, or up-to-date. A version badge shown elsewhere
   in the app simply means a newer version was found by a check
   — the badge is information, not an installed update.

### Automatic checks (opt-in)

- The **Check for updates automatically** toggle is **off by
  default**. You may have opted in during first-run setup
  (Privacy step) or here.
- When on, Gestu quietly checks about once a day and shows a
  badge when a new version exists. It never downloads or
  installs without your tap.
- With **Total Privacy Mode** on, checks are blocked — zero
  outbound traffic wins over update checks.

### Download and install

1. When an update is available, tap **Download update**.
   Progress is shown ("Downloading… 42%").
2. The download is **verified** before use: Gestu only accepts
   download addresses over `https://` (encrypted web traffic)
   and checks the file's SHA-256 fingerprint (a checksum) against
   the one published with the release. If the release provides
   no fingerprint, or the fingerprint does not match, Gestu
   refuses: "Couldn't verify this download. Please try again
   later." A mismatched file is deleted, never installed.
3. After a verified download, tap **Install update** to run the
   installer. Windows may show its normal installer prompts (and
   a SmartScreen warning for unsigned builds — see chapter 2).

### If a check fails

Network trouble, a missing release, or privacy mode all produce
plain failures instead of silent weirdness — see the
troubleshooting table in chapter 15.

---

## 15. Troubleshooting

Find your symptom. Each row gives the likely cause and the fix.

| Symptom | Cause | Fix |
|---|---|---|
| Chat or jobs do nothing / "no model" style errors | No model configured or enabled | Settings → Services & Local AI: enable a provider, paste its API key, Fetch Models, pick a model in Chat — or add a Local Models folder (chapter 3) |
| "That project is no longer available." / project not found | The folder was moved or deleted after the project was created | Re-pick the folder in Projects; scheduled/webhook jobs tied to the old path fail closed with this message by design |
| Keep says changes were saved but not merged: "unsaved changes" | You have uncommitted edits in the original folder | Save or shelve those edits, then merge the job branch with your Git tools (chapter 7) |
| Keep says not merged: "folder moved on… (or has conflicts)" | Your branch advanced since the job started, so a fast-forward is impossible | Merge the job branch manually in your Git tools; your work is safe in the job copy |
| Keep says not merged: "no branch checked out" | The original folder is in detached-HEAD state (no branch) | Check out a branch in your folder, then merge the job branch |
| "There are no changes to keep." | The job ended up changing nothing | Normal. Read the review; if the job missed the point, use Ask for changes or Undo… |
| Relay pairing code expired / phone can't complete pairing | Relay codes live 5 minutes; LAN codes 3 minutes, 5 tries | Start pairing again and enter the fresh code promptly; on LAN, don't burn attempts guessing |
| Phone shows 401 / unauthorized | Token expired (90 days), revoked, or wrong device | Re-pair the device (chapter 11); on the desktop, Revoke then pair fresh |
| Phone never sees approvals | Phone app closed, relay check pending or Total Privacy enabled | Open Gestu on both devices. If using the relay, check the privacy setting on the PC and use **Check now** under **Pair phone** when relay checks are enabled. |
| Voice stops: "microphone stopped after repeated silence" | The mic stopped 3 times in a row with no speech; Gestu retries at 300ms/600ms/1200ms, then stops cleanly | Check the right microphone is selected in Windows sound settings, speak promptly after pressing F9, and test dictation in Settings → Voice & Audio |
| Dictation captures nothing | Wrong/default mic, or Windows mic permission off | Settings → Voice & Audio dictation test; allow microphone access in Windows Settings → Privacy |
| "File is too large to save here." (Harness preview) | Preview saves are capped at 256 KB | Edit the file in your normal editor instead; the preview is for quick fixes |
| Save refused: "Read-Only sandbox…" | Harness sandbox is Read-Only (the default) | Switch the Harness sandbox to Workspace or Full Access (chapter 10), then save |
| Update check failed / "Download failed" | No network, dl.gestu.ca unreachable, or Total Privacy Mode blocks it | Check your connection; turn off Total Privacy Mode for a manual check; try again later (chapter 14) |
| "Couldn't verify this download." | The release gave no checksum, or the download didn't match it | Gestu refused on purpose. Retry later; do not install that file by hand from elsewhere |
| Create PR fails | `gh` (GitHub CLI) missing/not signed in, or job not pushed yet | Push first (chapter 7), install `gh`, run `gh auth login`, retry |
| Approvals pile up unanswered | Each request expires after 2 minutes as "No" | Answer in Chat banners or the Approve Center; the depth suffix ("+N more waiting") shows queue depth — work through the queue promptly |
| Sign-in / licence activation for Gestu Pro fails | Activation needs the network and a valid licence; Total Privacy Mode blocks it | Turn off Total Privacy Mode, check your connection, and activate from the **Pro card** in Settings → Services & Local AI. Free local/BYOK use needs no activation |

Still stuck? Developer & Diagnostics lets you export diagnostic
logs — attach them when reporting a problem.

---

## 16. Glossary — words Gestu uses

The first eleven entries match the in-app Help (`?`) wording.
The rest are one-line additions in the same spirit.

- **Worktree** — A safe copy of your project folder made for one
  job. Your original folder is untouched until you choose Keep.
- **Job** — One piece of work in a project, such as fixing a
  bug. Each job runs in its own safe copy.
- **Review changes** — See exactly what a job changed, file by
  file, in plain lines. Nothing is kept until you tap Keep.
- **Branch** — A named line of saved versions of your project.
  Each job gets its own branch so parallel jobs don't collide.
- **Model** — The AI brain doing the job. Gestu picks a good
  all-rounder by default; you can change it in Settings.
- **Tokens and cost** — Tokens are how the AI counts text —
  more text costs more. Gestu estimates cost per job and
  Standard mode asks before spending more.
- **Access levels** — Safe: look and suggest only. Standard:
  edits only in your folder and asks first. Full access: can do
  anything — pick only if you understand the risks.
- **Permission** — When a job needs to do something bigger —
  run a command or reach the internet — Gestu asks here first.
  Unanswered asks expire as No.
- **Side chat** — A quick question pane. It borrows this chat
  for context but never changes it — close it and nothing is
  saved.
- **Project** — A folder Gestu may work in, plus every job
  started in it.
- **Voice conversation** — Press F9 (or the voice button) and
  just talk: Gestu listens, answers out loud, then listens
  again. Press F9 again to stop.
- **Dispatch** — Sending off a job to run in its safe copy.
  "Dispatch a job" just means starting it.
- **Preset** — The access level a job runs under: Safe,
  Standard, or Full access (see Access levels). Presets are
  chosen per job; scheduled jobs bind one at creation time.
- **Gate** — One of the five permission questions (action,
  root, memory, plan, soul). Gates queue up; unanswered gates
  expire as No after 2 minutes.
- **Diff** — The file-by-file list of what changed: added lines,
  removed lines, and context. The review screen is a diff.
- **Safe copy / worktree copy** — The same thing as a worktree:
  the disposable copy a job edits, promoted to your folder only
  when you Keep.
- **Commit** — A saved snapshot in your project's history:
  "these files looked like this at this moment." Keep creates
  one labelled with the job title.
- **Fast-forward merge** — Moving your folder's branch straight
  forward to include a job's commits, possible only when your
  side has not diverged. It never rewrites history.
- **Pull request (PR)** — A proposal on GitHub to merge a
  branch into the main code, for review before it lands.
- **Provider** — A service that sells model access (OpenAI,
  Anthropic, Gestu Pro, and so on). You enable providers and
  paste their API keys in Settings.
- **API key** — Your secret code from a provider. Whoever holds
  it can spend your account's credit.
- **Token (pairing)** — The secret a paired phone presents to
  prove it is your phone. Desktop stores only its fingerprint;
  tokens expire after 90 days.
- **Relay** — The middleman server that passes sealed
  (encrypted) envelopes between your phone and desktop when
  they are on different networks. It cannot read contents.
- **Webhook** — A small HTTP "knock" a script sends to trigger
  a job, addressed to `127.0.0.1` with a secret token in the
  path (`webhook.port` holds the details).
- **Sandbox** — A walled-off mode limiting what the assistant
  may change. The Harness sandbox ranges from Read-Only (look
  only) to Full Access.
- **Steering** — Redirecting a reply while it streams: type and
  press Enter; your message queues as a chip and nudges the
  reply. Esc stops instead.
- **Ledger** — The record book of scheduled and webhook runs:
  what ran, when, and how it ended.
- **Soul** — The assistant's persona: standing instructions
  about how it should behave. Changes go through the soul gate.
- **Skill** — A saved workflow in a `SKILL.md` file that the
  assistant can follow on request. No marketplace involved.

---

## 17. Keyboard shortcuts & commands — quick reference

Every chord below is wired in the app today.

### Navigation & windows

| Keys | Does |
|---|---|
| Ctrl+1 | Chat |
| Ctrl+2 | Today |
| Ctrl+3 | Studio |
| Ctrl+4 | Harness |
| Ctrl+5 | Ledger |
| Ctrl+7 | Projects |
| Ctrl+, | Settings |
| Ctrl+Shift+T | Today drawer (in Chat); from Today, back to Chat |
| Ctrl+B | Toggle sidebar (from Settings/Harness: back to Chat with sidebar shown) |
| Ctrl+N | New conversation |
| Ctrl+K | Command palette — type to jump to a screen or action; ↑/↓ move, Enter opens, Esc closes |

Ctrl+6 is deliberately unbound (Settings owns Ctrl+,).

### Chat & voice

| Keys | Does |
|---|---|
| Enter | Send message; while replying, steers the reply |
| Esc | Stop a reply; close palette, then Help, then menus. Never dismisses an approval |
| F9 | Start/stop hands-free voice conversation (bare F9 only) |
| Ctrl+Shift+V | Also toggles the voice conversation |
| Ctrl+. | Stop the current reply |
| Ctrl+; | Toggle side chat |
| Ctrl+V | Paste a copied image/file to attach it |
| `?` | Open Help — only when you are not typing in a text box (otherwise `?` types normally) |

### Harness slash commands

`/goal`, `/plan [on|off]`, `/todos [add <task>]`, `/jobs`,
`/jobs kill <id>`, `/clear`, `/help` — see chapter 10.

### Command line

`gestu-cli status | projects | tasks | needs-you | dispatch |
approve | goto` — see chapter 12 for syntax and safety rules.

---

## What Gestu deliberately does not do

So you can trust the boundaries:

- No automatic merging beyond the fast-forward merge on Keep —
  diverged work is yours to merge with Git tools.
- No phone push notifications, and no starting jobs from the
  phone app in this release.
- No plugin marketplace, no cloud execution of your jobs — work
  runs on this PC.
- No global "never ask me anything" bypass buried in a corner:
  the Full Access Mode switch in Settings → General is explicit,
  warns in red when active, and is yours to turn back off.
- The in-app browser pane keeps downloads off and shares one
  browser profile across projects (per-project profiles are not
  offered).

If a future release adds any of these, this manual will say so
in the chapter that covers it — until then, treat their absence
as a promise, not an oversight.
