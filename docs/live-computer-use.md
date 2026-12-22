# Live computer use

What OpenAI's Skydive does, and which parts of it MasterControlProgram can adopt.
Research and design only. Sources were read on 2026-12-22. Skydive had been
public for eight days, so expect details to move.

**Short version.** Skydive is real, and the live screen feed and microphone are
as described. No source says it uses the camera. Its speed comes from OpenAI
owning the model connection, which an MCP server does not. The server can still
take over the watching: wait locally for the screen to change or settle, then
return one small image of what changed. That is the recommended first milestone.
Hands-free voice needs a separate companion program.

## What Skydive is

Skydive is a mode of the ChatGPT desktop app, not an API or an MCP server. It
launched on macOS on 2026-12-14 and on Windows on 2026-12-18 [1]. It runs on
GPT-6.1 Terra [3]. We found no developer API for it.

### The claims, checked

"Confirmed" means an OpenAI page says so. Nobody here has run the product.

| Claim | Status | Evidence |
|---|---|---|
| Live video instead of a screenshot loop | Confirmed | It "sends a live video feed of the entire desktop so the model can see the screen continuously, including while actions are running" [1] |
| Listens through the microphone | Confirmed | Voice enters the model "as a stream of audio tokens" [1]. Typing works too, and microphone access is optional [2] |
| Looks through the camera | Not found | Setup asks for screen, control and microphone access only [2][4]. OpenAI says the app "can only see what you can see on your computer screen" [4] |
| Talks through the speakers | Not confirmed | OpenAI describes replies as on-screen text, drawings and annotations. It contrasts text with "turn-by-turn voice" and says safeguards check what Skydive will "say or do" [1], but no page we read documents spoken replies |
| Hands free | Partly confirmed | OpenAI says you can do any task "just by talking to it" [1]. Starting a session is documented as a click or a shortcut [2] |

### How it behaves

| Question | Answer |
|---|---|
| Real video or sampled frames? | Not published. OpenAI uses "live video feed" and also "stream real-time audio and images to the model" on the same page [1]. Sampled frames would fit both phrases, but that is inference |
| Frame rate and resolution | Not published in any source we found |
| Latency | No absolute figure. OpenAI reports response time 17x faster (Default) or 26x (Fastest) than the same model in its older computer use, and about 2 minutes per OSWorld 2.1 task against 11 [1]. These are vendor measurements |
| Actions and perception | The model keeps seeing while actions run [1]. It clicks, types and scrolls, and can start while the user is still talking [2]. The action format is not published |
| Interruption | The user can redirect by voice or text during any action [2]. The turn-detection method is not published |
| User takeover | Moving the mouse or typing takes over, and Skydive can resume when the user pauses [2]. The help page adds that "some actions may continue" [4] |
| Stop | A Stop button, or Esc twice within one second [2] |
| Consent | Operating system permissions for screen, control and microphone [4]. It pauses for a few seconds for review before actions such as sending a message or permanently deleting files [1] |
| Automated checks | Fast probes escalate to a second reasoning tier, synchronously, before a flagged action proceeds [3] |
| Retention | OpenAI says images, video and audio are not stored. If a safety check flags a concern it may keep a transcript, a text summary of the screen and a record of actions [1] |
| Cost | Listening uses allowance even in silence. Paid use is 50 credits a minute at Default [4] |

The safeguards are not airtight. After fixes, 6 of 24 retested red-team findings
still reproduced and 2 partly did [3].

### Closest documented equivalent

OpenAI's Realtime API is the nearest thing a developer can build on. It takes
streaming audio, detects turns, and lets speech interrupt a response. Its image
support is a picture attached to a user message, not a video track [5]. Whether
Skydive uses it is not stated.

## What we have today

Checked against the source at v1.7.0.

| Need | Today | Gap |
|---|---|---|
| See the screen | `screen_capture`, `desktop_snapshot`: GDI capture, JPEG quality 80 | One image per call, always full resolution |
| See what changed | `desktop_snapshot` with `baseline_id` returns changed 32 px tiles, and works with `image: false` | The caller must ask. It returns rectangles, not a crop |
| Wait | `ui_wait` for windows and controls, `wait_for` for recorded events | Nothing waits on pixels, so canvas, video, game and remote-desktop content cannot be waited on |
| Act in bursts | `input_batch`: 32 steps, foreground guard, optional final capture | Pauses are fixed times, not "until the screen settles" |
| Read without pixels | `ui_find`, `ui_text`, `desktop_ocr` | None for this purpose |
| Hear | `audio_record` writes a WAV of up to 300 s; `audio_meter` reads levels | No transcription |
| Speak, or use a camera | Nothing | Both absent |
| Show activity | Red edge glow during input | Input only. It does not mark screen reading or recording |
| Yield to the user | Nothing | Input is injected with `dwExtraInfo: 0`, so our events carry no tag that tells them from the user's |

### The two open questions

**No capture path can downscale: confirmed.** All paths go through
`CaptureFrame::encode` in `src/win32/screen.rs`, which passes the captured width
and height straight to the JPEG encoder. `scale_x` and `scale_y` are hard-coded
to 1.0. The metadata already defines the mapping as `origin + pixel / scale`, so
adding a scale fits the existing contract.

**rmcp 1.3.0 or 3.x: not needed for the recommendation.** `Cargo.lock` pins
1.3.0, whose newest protocol is 2025-06-18. Version 3.0 added MCP 2026-07-28, and
3.17.0 is current [6]. The upgrade matters only for push (Approach B). It is two
major versions and needs its own decision. Separately, `rmcp = "1"` allows 1.8.0,
which has a source-breaking change [6], so take care with `cargo update`.

### Measured here

Three calls to the installed server on a 2940x1848 desktop, with no pixels
returned. This is a small sample, not a benchmark.

| Operation | Time |
|---|---|
| Capture and store a baseline | 59 ms |
| Capture, compare and store | 93 ms, 84 ms |

About 0.4% of pixels had changed. At this size the current code could check the
screen roughly ten times a second.

## What to adopt

### What the platform allows

- **MCP has no video type.** Tool results carry text, images, audio, resource
  links and embedded resources [7].
- **A server cannot start a stream.** "Every interaction begins with the client"
  [8]. Progress messages are text, and a resource update carries a URI, not data.
- **Claude takes still images.** The API documents no video or audio input block,
  and uses only the first frame of an animation [9].
- **Claude Code shows image results inline**, but may shrink them, and counts
  them against a 25,000-token default output limit [10].
- **Claude Code can be woken, with text.** Channels are a research preview with a
  text body [11]. MCP Events is a beta behind an environment variable, and Claude
  stops responding to events after 20 responses without a user message [10].

So the model sees the screen only when a tool returns, or when a program that
owns the conversation sends it an image.

### Ideas that carry over

| Skydive idea | Our version | Where it runs |
|---|---|---|
| Continuous sight | The server watches; the model gets a frame when something happens | Server |
| Seeing results during actions | Wait for change or settle inside `input_batch` | Server |
| Less delay per step | Downscaled frames and changed-area crops | Server |
| User input wins | Stop our input when the user touches the mouse or keyboard | Server |
| Instant stop | A global hotkey that cancels input and blocks more until released | Server |
| Drawing on the screen | Point at or circle a control on the existing overlay | Server |
| Spoken or on-screen replies | A `speak` tool using local Windows voices | Server |
| Live conversation | Microphone, turn detection and interruption | Companion |

### Why smaller frames matter

Claude charges one visual token per 28x28 px patch, capped at 4,784 on Claude 4.7
and later [9]. These figures use that formula on the measured desktop:

| Image | Tokens |
|---|---|
| Full 2940x1848 desktop | up to 4,784, after the API shrinks it |
| Downscaled to 1280x805 | 1,334 |
| Crop of the area that changed, 544x480 | 360 |
| Same crop with one 28 px change by the clock included, 2460x608 | 1,936 |

The last row shows why the wait needs an ignore list and should not simply box
every change together.

## What not to adopt

- **A fixed-rate frame feed.** At one 1280x805 frame a second, images alone add
  about 80,000 tokens a minute, and the model still reads them only between turns.
- **"Live video" as a product claim.** It would describe something MCP does not do.
- **Superhuman input speed as a goal.** Our eased pointer lets a person follow
  along. OpenAI needed a new real-time safety stack to go faster [3]; we have none.
- **Automatic resume after the user takes over.** A pause in typing is not
  permission. Resume should need a new tool call.
- **Always-on listening in this server.** It runs with administrator rights and
  starts with the client. A microphone loop does not belong in it.
- **Camera capture for now.** Skydive does not document it and no use for it has
  been named. If one appears, make it a single still per call through Media
  Foundation [12], off by default.
- **Raw audio results.** The Claude API documents no audio input, so transcribe
  first.

## Approaches

### A. The server watches, the model looks

Add downscaling, changed-area crops and a wait for visual change or settling.
Then add those waits to `input_batch`, plus user takeover and a stop hotkey.

- **Works in:** any MCP client that shows image results. No protocol change.
- **Cost:** small to moderate, inside existing modules. No rmcp upgrade.
- **Limits:** the model still thinks in turns. It cannot notice anything while no
  tool call is open, and there is no voice conversation.

### B. A, plus push to wake the model

The server sends a short text event, such as "the build window changed", and the
model then calls a tool to look.

- **Works in:** Claude Code only, on the evidence here.
- **Cost:** Events needs MCP 2026-07-28, so rmcp 3.x, and we found no Events
  support in rmcp. Channels need the older handshake [10] and, for custom servers, a
  development flag [11].
- **Limits:** both routes are previews, are documented for text or JSON rather
  than images, and require opposite protocol versions.

### C. A companion program that owns the conversation

A separate, unelevated app holds the session, microphone, speakers and stop
button, and uses this server for its hands. There are two ways to build it:

1. **Claude through the Agent SDK.** An open session accepts follow-up messages
   with images and can be interrupted [13]. Speech is converted to and from text
   locally. It is still turn-based.
2. **A realtime speech model** such as OpenAI's Realtime API [5], calling our
   tools. This is closest to Skydive's conversation, but it adds a second vendor,
   API billing, and audio and screen images leaving the machine.

- **Cost:** large. It is a new product with its own interface, installer, consent
  flow and running costs.
- **Limits:** neither option is shown to match Skydive's response time.

### Speech components, for B or C

- **Out:** SAPI 5 (`ISpVoice`) suits an unpackaged Win32 program. Microsoft lists
  the newer `SpeechSynthesizer` among APIs that need package identity [14].
- **In:** `Windows.Media.SpeechRecognition` needs package identity [15]. The newer
  on-device API is experimental and needs MSIX packaging [16]. A bundled local
  model such as whisper.cpp avoids both, but adds a native build and a model file.
- **Already available:** Claude Code's `/voice` dictates into the prompt. It
  streams audio to Anthropic and is started with a key [17], so it is not hands
  free.

## Recommendation

Build **Approach A**. It improves every client, needs no preview feature or major
upgrade, and is also the base that B and C would need. Revisit B when Events
leaves beta and rmcp supports it. Treat C as a separate product decision, to make
after trying Skydive on Windows and deciding whether voice is the part wanted.

### First milestone: smaller frames and a visual wait

**1. Downscaling.** Add an optional `max_edge` to `screen_capture`,
`desktop_snapshot` and `input_batch` capture.

- Shrink after comparison and OCR and before encoding, so baselines and text
  recognition keep full resolution.
- Report the real `scale_x` and `scale_y`. Mouse tools keep taking physical
  pixels, and the result states the conversion.
- Leave the default unchanged, so existing callers see no difference.

**2. `desktop_wait_visual`.** Block until the target changes or settles, then
return one image.

| Input | Meaning |
|---|---|
| `target` | Same shapes as `desktop_snapshot` |
| `until` | `change`, or `settled` after `quiet_ms` without change |
| `baseline_id` | Optional starting frame, so a change between calls is not missed |
| `ignore` | Rectangles to skip, such as a clock or a spinner |
| `min_changed_pixels` | Noise floor |
| `return` | `crop`, `full` or `none`, with `max_edge` |
| `timeout_ms`, `operation_id` | Bounded, and cancelable through `desktop_cancel` |

The result reports `satisfied`, `timed_out`, `canceled` or `failed`, as `ui_wait`
does, plus the changed regions, frames checked and elapsed time. A timeout returns
the last frame.

Three details in the current code shape this:

- **The glow.** Each capture hides the activity glow and waits for the compositor.
  Polling that way would make the glow flicker after every input. Hide it once per
  wait, and keep waits short. The guard that hides it also holds a lock other
  captures need, so hiding has to be separated from that lock first.
- **The capture lock.** A second capture fails at once if one is running. The wait
  must release the lock between polls.
- **Polling first.** Start with GDI at about five checks a second. Desktop
  Duplication reports changed rectangles itself and waits for new frames [18], but
  adds Direct3D and recovery when access is lost. Move to it only if measurements
  justify it.

**Measure before and after**, on five fixed tasks: a menu, a dialog, a slow page
load, a form and a canvas app.

| Measure | Target |
|---|---|
| Tool calls per task | At least 30% fewer |
| Image tokens per task | At least 60% fewer |
| Time from visible change to tool result | Under 400 ms at the median |
| Click accuracy from downscaled frames | No worse than full resolution |
| False wakes on an idle desktop, clock ignored | None in 10 minutes |

These targets are proposals, not predictions. If click accuracy drops, raise the
default suggested `max_edge` or crop more before going further.

### After that

1. `until_settled` as an `input_batch` step, replacing guessed pauses.
2. User takeover and the stop hotkey.
3. Pointing and labels on the overlay, then `speak`.

## Privacy and safety

**What leaves the machine.** Every returned image goes to the client and its model
provider. Claude Code also saves original image bytes under `~/.claude/projects/`
[10]. OpenAI's no-retention statement covers Skydive, not this server. Crops help,
since they send less of the screen.

**Watching must be bounded and visible.** A wait has a target, a deadline and a
cancel path. It stops when its call ends, and frames stay in memory under the
existing limits of four frames, 64 MiB and two minutes. Because the glow is hidden
during a wait, show a steady "watching" mark in a separate window. A mark that does
not animate does not register as a change.

**User takeover needs care.** The obvious test is to treat non-injected input as
the user's, using the flag Windows sets on injected events [19]. That can fail over
remote desktop software that injects the user's own input. Tag our events through
`dwExtraInfo` instead, and treat everything untagged as the user. Other automation
tools would then also stop us, which is the safe direction.

**Stop must not depend on the model.** The hotkey should work inside the server:
cancel the current batch, release held keys, and refuse input until the user
clears it. It does not cover PowerShell, UI Automation or other tools unless they
check the same state, so document its exact scope.

**Screen text is untrusted.** Anthropic warns that Claude may follow instructions
found on web pages or in images [20]. Faster looking gives injected text more
chances to act and a person less time to notice. This server has no confirmation
step of its own and runs with administrator rights. Keep client approval on for
sending, deleting, paying and changing accounts.

**Microphone and camera, if ever added.** Off until enabled by the user outside
the model's reach, with a visible indicator throughout, a time limit, no silent
start and no recording kept by default. Speech from the room is untrusted too: a
video or another person can say a command.

## Sources

OpenAI, primary:

- [1] Meet Skydive: https://openai.com/index/meet-skydive/
- [2] Skydive documentation: https://learn.chatgpt.com/docs/features/skydive
- [3] GPT-6.1 Terra system card, Skydive appendix: https://deploymentsafety.openai.com/gpt-6-1-terra/skydive
- [4] Using Skydive on Mac and Windows: https://help.openai.com/en/articles/20001745-using-skydive-on-mac-and-windows
- [5] Realtime conversations: https://developers.openai.com/api/docs/guides/realtime-conversations

MCP and Anthropic, primary:

- [6] rmcp: https://crates.io/crates/rmcp, 1.8.0 notes: https://github.com/modelcontextprotocol/rust-sdk/releases/tag/rmcp-v1.8.0, 3.0 migration: https://github.com/modelcontextprotocol/rust-sdk/discussions/969
- [7] MCP 2026-07-28, tools: https://modelcontextprotocol.io/specification/2026-07-28/server/tools
- [8] MCP 2026-07-28, message patterns: https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns, Events extension: https://modelcontextprotocol.io/extensions/events/overview
- [9] Claude vision: https://platform.claude.com/docs/en/build-with-claude/vision
- [10] Claude Code MCP: https://code.claude.com/docs/en/mcp
- [11] Claude Code channels: https://code.claude.com/docs/en/channels-reference
- [13] Agent SDK streaming input: https://code.claude.com/docs/en/agent-sdk/streaming-vs-single-mode
- [17] Claude Code voice dictation: https://code.claude.com/docs/en/voice-dictation
- [20] Claude computer use tool: https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool

Microsoft, primary:

- [12] Media Foundation capture: https://learn.microsoft.com/en-us/windows/win32/medfound/audio-video-capture-in-media-foundation
- [14] WinRT APIs that need package identity: https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/desktop-to-uwp-supported-api
- [15] Speech recognition: https://learn.microsoft.com/en-us/windows/apps/develop/input/speech-recognition
- [16] Windows AI speech recognition: https://learn.microsoft.com/en-us/windows/ai/apis/speech-recognition
- [18] Desktop Duplication: https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/desktop-dup-api
- [19] Injected input flags: https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-msllhookstruct

Secondary coverage was searched for frame rate, latency, camera and speech output.
It gave no figures and no camera support, so nothing above rests on it.
