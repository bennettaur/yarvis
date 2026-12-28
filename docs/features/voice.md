# Voice

Talk to the assistant and hear it answer. The microphone is on the Chat tab and
in Omni Chat, and in the [Android app's](#on-android) chats. A spoken message goes to whatever model that chat is set to, in
the same conversation, and shows up in the transcript labeled `spoken`.

## Set up

Voice needs a speech-to-text backend and, if you want spoken replies, a
text-to-speech backend.

- **Local, no key:** run the mlx-audio speech server on your Mac. The quickest
  way is the **Voice** page: press **Start**, then **Use for voice**. See
  [Running the local speech server](../voice-server.md) for what that does and
  how to run it yourself instead.
- **Cloud:** a Gemini key covers both speech to text and text to speech. A
  Hugging Face token covers speech to text only.

Then set **Speech to text** and **Text to speech** under **Settings → Voice**
and press **Test voice**. Press **Test microphone** there too, to check Yarvis
can hear you.

## Use it

1. Open the **Chat** tab, or summon Omni Chat with Control+Shift+Space.
2. Press the **microphone** and speak.
3. Press it again to send. The recording is transcribed and sent as your
   message.

The controls beside the microphone:

- **Speak replies** reads the answer aloud as it streams, one sentence at a
  time. Speech starts about a sentence behind the model, not a whole answer
  behind. Code blocks are skipped.
- **Auto-stop** sends your message when you finish talking, so one press is
  enough. See [Auto-stop](#auto-stop). It is off by default.
- **Continuous** keeps the microphone open and sends each turn when you
  finish talking, so you don't press anything between turns. See
  [Continuous mode](#continuous-mode). It is **off by default** on purpose:
  with it on, anything said in the room can become a message.
- **Stop** closes the microphone, silences speech, and drops the recording and
  any queued spoken message. The reply itself carries on as text. To cancel it, press
  the **Stop** in the message box. Pressed while the browser is still asking to
  use the microphone, it keeps the microphone from opening.

You can record a message while the assistant is replying or waiting for an
approval. It shows as **queued** and is sent when the reply ends. It never
answers the approval. Press the **Stop** beside the microphone to take it back
before then. If you also queued typed messages, those go first. When a reply
fails or you stop it, typed messages wait for you, and the spoken one waits with
them.

Switching to another chat drops everything you said to the old one, including a
recording still open or being transcribed. What you say after the switch goes to
the new chat. Switching to another tab drops it all too.

Recording stops the spoken reply, and a reply that starts while you're talking
isn't spoken. The text still arrives.

A push-to-talk recording is capped at 60 seconds. When the cap ends a
recording and no speech was heard, it is thrown away rather than sent. A
recording you stop yourself is sent unless it is silent. Either way, a dropped
recording says **Didn't hear anything**, which usually means the browser is
using the wrong microphone. Pick another under
[Settings → Voice](#settings).

## Auto-stop

Tick **Auto-stop**, then press the microphone and speak. When you finish, your
message is sent and the microphone closes. Press the microphone for each new
message, or press it again while you talk to send early.

It decides that you've finished the way [continuous mode](#continuous-mode)
does, with the same turn detector, so it needs `uv` on the server's machine and
its first start can take a few minutes. The rest is as without it: a recording
is capped at 60 seconds, and opening the microphone stops the spoken reply. If
the turn detector fails while you're talking, the recording is dropped and an
error says so. Minimising Yarvis, or switching to another browser tab, closes
the microphone and drops the recording.

With **Continuous** on, Auto-stop does nothing, since each turn already ends by
itself.

## Continuous mode

Tick **Continuous**, then press the microphone once. It stays open until you
press it again or press **Stop**.

Yarvis decides when you've finished a turn in two steps:

1. [Silero VAD](https://github.com/snakers4/silero-vad) listens for speech and
   for pauses in it.
2. At each pause, [Smart Turn](https://github.com/pipecat-ai/smart-turn) judges
   from your tone and phrasing whether you're done or only thinking. "Can you
   draw the login flow?" ends a turn about a third of a second after you stop.
   "I want to add, um…" doesn't.

If Smart Turn keeps saying you aren't done, 3 seconds of silence ends the turn
anyway. A turn is capped at 60 seconds.

While the assistant is replying:

- What you say is still heard. A turn you finish mid-reply shows as
  **queued**, and is sent when the reply ends. Several queued turns go as one
  message.
- Starting to talk stops the spoken reply, and the rest of that reply isn't
  spoken. The text still arrives. That's true even before the reply starts
  speaking, while the assistant is still thinking. A reply that starts while
  you're already talking isn't spoken either.
- A turn that starts over the spoken reply, or within a second and a half of
  it ending, and mostly repeats its words is dropped: it's the reply leaking
  back into the microphone, not you. Over the reply, a one-word turn that is
  also a word of the reply, like "yes", is dropped too. After the reply ends,
  a turn needs at least three words to be dropped, so a short answer to its
  closing question goes through. This is a check on the transcript, so a badly
  misheard echo can still get through as a turn.

Switching to another chat drops queued turns and one you're in the middle of
saying. The microphone stays open for the new chat.
Switching to another tab, closing Omni Chat, or opening Omni Chat over the Chat
tab closes the microphone, and drops queued turns. Minimising Yarvis closes
the microphone too, though turns already queued are still sent.

Both models run on your Mac in a small Python process the app starts the first
time you use continuous mode or auto-stop. It needs [uv](https://docs.astral.sh/uv/)
(`brew install uv`). The first start installs its Python packages (a few
hundred MB, once) and downloads both models (about 10 MB) into the Hugging Face
cache, so it can take a few minutes. The status beside the microphone says
**Starting turn detection…** until it's ready, followed by the latest line of
the detector's output. The process listens only on `127.0.0.1`, needs a token
the app gives it, and stops when Yarvis quits. Only the finished turn's audio
goes on to your speech-to-text provider.

To have Yarvis hear everyone on a call rather than just you, capture the
meeting's Chrome tab instead. See
[Listen to a meeting](browser.md#listen-to-a-meeting).

On a network that blocks PyPI or Hugging Face, set `UV_INDEX_URL` (or
`UV_DEFAULT_INDEX`), `HF_ENDPOINT`, a proxy (`HTTPS_PROXY`) or a CA bundle
(`SSL_CERT_FILE`) in the environment the Yarvis server runs in. The turn
detector and the local speech server inherit them.

If a spoken reply keeps cutting itself off, the microphone is hearing the
speakers. Use headphones.

## On Android

The Android app has the same microphone, **Speak replies**, **Auto-stop** and
**Continuous** below the message box, and uses the same settings. Set voice up
in the web UI first. Turning one of these on or off changes it for every client.

The first tap on the microphone asks for permission. If you refused and Android
no longer asks, **Open settings** goes to the app's permissions.

**Hands-free**, at the top of a chat, swaps the messages and the message box for
a large microphone and **Stop**. The phone only shows what it's doing, such as
**Listening…** or **Thinking…**. It needs both speech to text and text to
speech.

- Replies are read aloud even with **Speak replies** off. That setting isn't
  changed.
- **Auto-stop** and **Continuous** are still there. With Auto-stop, one tap is
  one message. With Continuous, you tap once and keep talking. With neither, tap
  again to send.
- An approval still shows in full, with larger **Approve** and **Deny** buttons.
  You answer it by tapping, never by voice. Errors show too, and a failed reply
  has its **Retry**.
- **Stop** also stops the reply itself, not only the speech.
- The screen stays on until the answer has been read out.
- If a call, another app, an unplugged headset or leaving the chat cuts a reply
  off, hands-free says so. The text is there when you exit.
- **Exit** or Back brings the messages back. Switching tabs or apps closes the
  microphone but leaves hands-free on. It turns off by itself if speech is no
  longer set up.

A few things differ from the web:

- Voice runs only while the chat is on screen. Leaving the chat, switching to
  another app, locking the phone or signing out closes the microphone, stops
  speech, and drops the recording and any queued turns. So does a call, or
  another app taking over the sound. Opening another chat closes a continuous
  microphone too, where the web keeps it open for the new chat.
- Other apps' sound stops while the microphone is open, and from when a reply
  starts being spoken until it ends, pauses for tools included. During a call the microphone doesn't open and replies aren't spoken.
- There is no microphone to pick. The phone chooses one.
- Stopping the reply with the message box's own **Stop** silences it too.
- Unplugging or disconnecting headphones stops the spoken reply, so it doesn't
  carry on from the phone's speaker.
- With Bluetooth headphones, replies play in the headphones and the phone's own
  microphone listens.
- In continuous mode the microphone turns off after 5 minutes with no speech and
  no reply running or being spoken. A line above the message box says so.
  **Continuous** stays on, so tap the microphone to carry on.
- The screen stays on while the microphone is open, and until a reply being
  spoken ends.

## The Voice page

The **Voice** tab in the nav rail has three parts.

### Local speech server

- **Start** and **Stop** run the mlx-audio server on `127.0.0.1` at the port
  shown (8000 by default). It needs [uv](https://docs.astral.sh/uv/)
  (`brew install uv`). The first start downloads the server's Python packages,
  so it takes a while.
- **Start automatically with Yarvis, and restart after a crash** is off by
  default. See [Starting it automatically](#starting-it-automatically).
- If an mlx-audio server you started yourself already answers on that port,
  the page says **Running (started elsewhere)**. One another Yarvis instance
  started says which instance. Yarvis uses either but only the instance that
  started a server can stop it.
- If some other program answers on the port, the page says **Port in use**
  and won't use it. Choose a different port.
- **Use for voice** adds the server under **Settings → LLM Providers** as
  `Local speech` and tags its models for speech. If speech to text or text to
  speech isn't set yet, it also picks the starter models.
- **Models** lists the verified local models. **Download** fetches one into the
  Hugging Face cache, so its first use doesn't stall. **Server output** shows
  the server's log.

A server Yarvis started stops when Yarvis quits.

#### Starting it automatically

With **Start automatically with Yarvis, and restart after a crash** ticked,
Yarvis starts the server right away and each time Yarvis starts. It also starts
it, if it isn't running, when you turn voice on: when you tick **Speak
replies**, **Auto-stop** or **Continuous**, pick a different speech provider or model, or
activate a different saved voice.

- **After a crash**, Yarvis restarts it after 5 seconds, and waits twice as
  long after each further crash. After 5 restarts in a row it stops trying and
  shows the error. A server that ran for 10 minutes starts a new count. One
  ended on purpose (a normal exit, or SIGTERM) isn't restarted. If Yarvis
  itself crashed and took the server back afterwards, it can't tell how that
  server ended, so it restarts it either way.
- **Stop** keeps it stopped until you press **Start** or restart Yarvis.
- **Missing models** aren't downloaded for you. If voice is set to use a model
  on this server that isn't downloaded, the page names it and the server isn't
  started. The same goes when voice isn't set to use this server and none of
  the models under **Models** is downloaded. The server starts once you
  download the model there. For a model that isn't listed, press **Start** and
  it downloads on first use.
- **A server started elsewhere** is used as it is. If it stops, Yarvis doesn't
  replace it until Yarvis restarts, or you turn voice or this setting on again.
- Only the instance of Yarvis that runs the background work does this, which is
  the main one unless `YARVIS_BACKGROUND_WORKERS` says otherwise.

### Voices

A saved voice is a name, a text-to-speech provider and model, an optional voice
id, and an optional clip to clone from. You can keep up to 100 saved voices.

- **Record clip** records up to 15 seconds from the microphone. Press it again
  to stop; the bar beside it shows how loud you are. A silent recording isn't
  saved, and neither is one that reaches the limit with no speech heard. **Upload clip** takes any audio file. Either way, Yarvis converts
  the clip to 16 kHz mono WAV and stores it in `~/.yarvis/voices/`. **Play
  clip** plays the stored clip back, so you can check it before cloning from it.
  Press it again to stop.
- **Clip sent as** decides how the clip reaches the server. **File path** is for
  mlx-audio, which reads the file itself. **Inline audio** sends the audio in
  the request, which is what vLLM-Omni expects. A file path is only sent to a
  server on this machine; a remote provider always gets the audio, since the
  path would name your home folder.
- **Activate** makes replies speak in that voice on every surface. With no voice
  active, replies use the text-to-speech settings in **Settings → Voice**.
- **Test** plays a short phrase in the voice. Press it again to stop.

### Studio

Type some text, tick the voices to use, and press **Generate**. You get one take
per voice, each with a player.

- **Save** copies a take to `~/Downloads/Yarvis Voice/` on the server's
  machine. **Show in Finder** shows the saved file. It works only in the
  desktop app with the server it started; with a remote server it says it
  can't, and a browser shows **Saved** instead.
- Each **Generate** deletes the previous takes. Saved copies in Downloads stay.
- **Translate to** speaks a translation instead. Pick the chat model that
  translates under **Translation provider** and **Translation model**. The
  translation is shown above the takes.

## Safety on spoken turns

You never proofread a transcript the way you proofread typed text. So on a
spoken turn, the assistant asks before anything irreversible:

- deleting a task or forgetting a memory,
- archiving a workspace,
- starting work on an issue, or launching a session,
- adding a repo to a workspace,
- filing a JIRA ticket,
- syncing branches,
- sending an instruction to a running session,
- delegating to a specialist.

Every MCP tool asks too, even one you allowed. The assistant is
told to warn you that it's waiting on an approval. Reading, recalling and creating tasks run
without asking.

## Settings

Settings → Voice:

- **Microphone:** which microphone to record from, for every voice feature.
  **Test microphone** shows a level bar while you talk, then plays the recording
  back. In a browser, the microphones' names appear once you've allowed
  Yarvis to use one. If the picked microphone isn't connected, the default one
  is used.
- **Speech to text:** provider, model, and an optional language.
- **Text to speech:** provider, model and voice.
- **Speak replies**, **Auto-stop** and **Continuous** defaults.
- **Voice cloning & server-specific fields**: a **Reference clip** and up to
  32 **Extra request fields**. An extra field can't set `model`, `input` or
  `ref_audio`, which come from the request itself. See
  [Cloning a voice](../voice-server.md#cloning-a-voice-with-moss-tts-nano).

The microphone is kept in the browser or Mac app you picked it in. The rest are
stored in `voiceConfig` in `~/.yarvis/settings.json`, so every
surface shares one setup. Saved voices are under `voiceProfiles` in the same
file, and the server's port and automatic start under `speechServer`.

Which models appear in each picker comes from the model catalog. Each model is
tagged with what it can do (`chat`, `stt`, `tts`, `vision`, `embed`, `decision`,
`reasoning`). Edit the tags under **Settings → LLM Providers → Models**, or for a
custom provider, in its own model list in the provider form. In **Models**, the
first edit copies the provider's list into your settings, and **Reset to
built-in list** (**Reset to provider's list** for a custom provider) undoes it.
Model names are free text, in the form `namespace/name` with an optional
`:tag`.

For troubleshooting, see
[the speech server guide](../voice-server.md#troubleshooting).
