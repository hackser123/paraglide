# Paraglide

A Skydive-style assistant for Windows, written in Rust and run by Claude, ChatGPT or a model in Ollama. A small blob floats at the top of the screen. Type or talk to it, and it moves the mouse and types for you. It stops and asks before anything risky.

## Start

1. Download `Paraglide.exe` from [Releases](https://github.com/hackser123/paraglide/releases/latest) and open it.
2. Press **Start**. The Claude app opens with a message filled in. Press Enter there once.
3. Type or talk in Paraglide. Your messages go to that chat, and the replies show in Paraglide.

The first time Claude uses the screen, Paraglide asks whether the Claude app may do that.

You can also type "use Paraglide" in any chat in the Claude app that has the Paraglide tools.

## Pick a model

Hold the icon for a moment. Below the effort slider are the icons of Claude, ChatGPT and Ollama. Slide down onto one and let go. The icon at the top changes to match. You can also pick under **...** > **Talk to**. Each one has its own conversation.

Claude and ChatGPT each work in two ways. Pick one under **...** > **Through**.

| | Claude app or ChatGPT app | Own sign-in |
|---|---|---|
| Sign-in | None | Press Connect once |
| Your messages go to | The chat that is open in that app | A separate chat run by Paraglide |
| Keep open | That app | Only Paraglide |
| Model | Picked in that app | Picked in Paraglide |

### ChatGPT

**Own sign-in** uses OpenAI's own Codex program, which comes with the ChatGPT app for Windows, and your ChatGPT plan's limits. It uses OpenAI's Fast option, which uses up the limits sooner with some models. Paraglide never sees your password.

**ChatGPT app** needs Paraglide's tools added once. Run this with the `codex` program, then restart the ChatGPT app:

```
codex mcp add paraglide -- "C:\path\to\Paraglide.exe" --bridge
```

Then add `tool_timeout_sec = 3600` under `[mcp_servers.paraglide]` in `.codex\config.toml` in your user folder, so the chat can wait for your next message. `codex mcp remove paraglide` undoes it.

The ChatGPT app only lets other programs find its message box when it is started in a certain way. Paraglide starts it like that if it is closed. If you opened it yourself, quit it (File > Exit) and send your message again.

### Ollama

Install [Ollama](https://ollama.com) and download a model that can use tools and see pictures. Paraglide lists the models you have under **...**. Models on this computer need no sign-in, and your screen stays on this computer. For Ollama's cloud models, press **Sign in** under **...**; screenshots then go to Ollama.

### Claude

Both ways use your Claude plan's normal limits, never an API key. In Claude app mode, just type or talk. Paraglide writes your message in the chat that is open, sends it, and goes back to the app you were in. Open another chat and your next message goes there. It does not send if that chat has an unfinished message. Each chat asks once before it may use the computer, unless you turn that off. After a message, the chat listens for the next one, which uses a little of the plan, so it stops after about ten quiet minutes. Your next message wakes it.

The Claude app finds Paraglide through the `paraglide` entry under `mcpServers` in its `claude_desktop_config.json`. Restart the Claude app after changing it or updating Paraglide. If you move `Paraglide.exe`, change the path there. To undo it, remove the entry.

## Controls

**Voice:** Whisper recognizes speech on this computer, so your voice is not sent anywhere for that. The recognized text goes to the model you picked. It is in `%USERPROFILE%\.paraglide-voice` (`base.en.bin` is the fast model; without it, the more accurate `small.en.bin` is used) and is English only. Delete that folder to remove it; Paraglide then falls back to Windows dictation. While the mic is on, the icon grows with the sound, and a pause ends your sentence. If you mute while talking, what you said so far still counts. Press the X next to it to drop it before it is sent.

**Push to talk:** hold F8 in any app, speak, and let go. All you said while holding it becomes one message, also with pauses in it, and Paraglide does nothing on the screen until you let go. To change the key, open **...**, click the key next to **Push to talk** and press another one, a few together (such as Ctrl and M), or a side button of the mouse. The key also keeps its usual job in the app you are in, so pick one you do not need there. Paraglide only looks at the keys you chose, and at the others only while you are choosing.

**Sound:** **...** > **Sound** picks the microphone and the speaker. The bar shows how loud the microphone is. Paraglide listens to the default microphone, so picking one changes it in Windows too. The speaker is only for Paraglide's voice.

**Effort:** hold the icon for a moment and it turns into a slider, from Low to Max. Slide, then let go. Higher effort thinks longer and uses more of your plan. It applies from your next message. In app mode, Paraglide passes your choice to the chat, which sets it if it can.

**Speed mode:** hold the icon, slide down onto the lightning bolt and let go. Do the same to switch it off, or pick an effort level. Every model then thinks as little as it can, so it answers sooner but makes more mistakes on hard tasks. With its own sign-in, Claude also uses Sonnet. ChatGPT and Ollama keep the model you picked. In app mode, Paraglide asks the chat to work this way. A small bolt on the icon shows that it is on.

| Do this | To |
|---|---|
| Click the blob | Open or close the text box |
| Drag the blob | Move it to the left, middle or right |
| Square button, or Esc twice | Stop at once |
| Hold F8 | Push to talk: the mic is on while you hold it, in any app. Let go to send |
| Ctrl+Alt+Space | Show or hide |
| Ctrl+Alt+D | Switch between voice and typing |
| Type or say something while it works | Cut in. It lets go of any key it holds and does what you said |
| Click anywhere yourself | Interrupt. It looks again before going on |
| ... button | Speed, model, caption colours and other settings |

Claude has its own coral pointer, so your mouse stays where you left it. Windows has only one real mouse, so Claude borrows it for a split second to click, and never while you are moving it. Hovering and dragging hold it for longer.

## When it asks

It waits for **Approve** or **Dismiss** (or say "approve" or "no"). It never goes ahead by itself.

- Buttons with words such as send, buy, delete, install, accept or sign in.
- Enter, unless you are in a search box, an address bar or a text editor.
- Shortcuts that are not on a list of harmless ones.
- Anything typed into a command line, links that carry extra data, and files dropped in a folder.
- Anything Claude itself flags as risky.

It never types into password boxes. These checks are in the app, so Claude cannot skip them. They match English words, so a risky button with an unusual or non-English label can be missed unless Claude flags it. Turn on **Ask always** to approve every step.

Untick **Stop if risky** under **...** to switch these questions off. Claude can then send, buy, install and delete without you pressing Approve. This also applies to ChatGPT and Ollama. It still never types passwords, and a new chat still asks once before it may use the computer. Only you can change this setting.

**Look things up:** Claude and ChatGPT use their own web search, so no browser opens. What they search for shows in a small card, with the sites found if ChatGPT says so. In the Claude app, web search has to be on in that chat. Models in Ollama look in Wikipedia.

**Work while I use the PC:** turn this on under **...** and the AI works in a window behind yours, without your mouse and keyboard and without taking the front. It clicks, types and scrolls through what Windows offers to screen readers, so it depends on the app. Dragging, hovering, holding keys, shortcuts and games do not work that way; turn it off for those. A window it opens can show for a moment before it goes behind yours. Risky steps still ask, and Escape twice still stops it.

**Drawing:** ask it to show or explain something, or to draw a picture, and it draws on top of your screen: arrows, circles, boxes, highlights, lines and labels. Clicks go through the drawing and nothing in your apps changes. It fades by itself, 20 seconds later unless the AI chose another time. **Clear drawing** below the icon, or Escape twice, takes it away at once. It does not follow when you scroll.

Turn on **Always let Claude use this PC** to skip the question each new chat asks first. Any Claude chat that uses Paraglide can then see your screen and use the mouse and keyboard. After you press Stop, it still asks. The ChatGPT app always asks.

## Voice

For good accuracy, turn on **Settings > Privacy & security > Speech > Online speech recognition** in Windows. Your speech then goes to Microsoft to be recognised. With it off, an older offline recognizer is used. It mishears more, so your words go in the text box for you to check.

## Good to know

- While it works, screenshots of your screen go to Claude, or to OpenAI if you picked ChatGPT. Close anything private first.
- The model needs seconds to think about each new screenshot. For anything that moves or is timed, it tells Paraglide what to watch for, and Paraglide reacts by itself, in about a tenth of a second in tests. It watches for colours and for changes, so it can miss things that need reading or understanding.
- While it holds a key or does anything else that takes longer than 1.5 seconds, the model keeps looking and thinking, and can drop that and do something else. Deciding on a new plan still takes the model a second or more. This sends more screenshots, so it uses up more of your plan.
- It cannot control apps that run as administrator.
- After an update, the first start can take up to half a minute while a virus scanner checks the new file.
- It is for your own use. Anthropic does not allow offering Claude plan sign-in to other people through your own app.

## Build

`cargo build --release`, then run `target/release/paraglide.exe`. The rules for asking are in `src/risk.rs`. The connections to ChatGPT and Ollama are in `src/brain.rs`.

## Voice files

Voice recognition is in `src/whisper.rs`. The program and voice model it uses are too big to keep here. Put them in `%USERPROFILE%\.paraglide-voice`:

1. Unpack `whisper-bin-x64.zip` from the [whisper.cpp releases](https://github.com/ggml-org/whisper.cpp/releases) into a folder named `program`, so that `program\Release\whisper-server.exe` exists.
2. Save [`ggml-base.en-q5_1.bin`](https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.en-q5_1.bin) as `base.en.bin`.

## Logos

`src/chatgpt.alpha` is the OpenAI logo from [Simple Icons](https://simpleicons.org). It belongs to OpenAI. Paraglide is not made or endorsed by Anthropic, OpenAI or Ollama.
