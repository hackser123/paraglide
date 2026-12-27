Get `Paraglide.exe` below, put it in a folder of its own and open it. If you have an older version, close it first and replace the file.

**New in 0.3.7**
- **Paraglide now shows in screen shares and recordings,** with its cursor, its drawings and what you type in it. This is on after updating. To hide it, turn off **Show in screen shares** under **...**. It blinks in the share for a moment when the AI takes a screenshot, and is gone while the AI reacts to something by itself.
- **Models in Ollama see your screen with every message.** Before, they only saw it if they asked to look, and small models often did not.
- **Drawing understands small models better,** for example when they call a box a "square".
- Not yet tested: a real video call, and a real Ollama model.

**New in 0.3.6: drawing on the screen**
- Ask the AI to show you where something is, or to draw a picture, and it draws on top of your screen: arrows, circles, boxes, highlights, lines and labels. Clicks go through, and nothing in your apps changes.
- Drawings fade by themselves. **Clear drawing** below the icon, or Escape twice, takes them away at once.
- If you use the Claude app, restart it once after updating.
- Tested with ChatGPT. Not yet tested with Claude or Ollama, over fullscreen games, or on a second monitor.

**New in 0.3.5**
- **Work while I use the PC:** turn it on under **...** and the AI works in a window behind yours, without your mouse and keyboard. Games, dragging, holding keys and shortcuts do not work that way, and some apps may ignore it.
- **Look things up without a browser:** Claude and ChatGPT use their own web search, and models in Ollama look in Wikipedia. A small card shows what is being looked up. In the Claude app, web search has to be on in that chat, and the app has to be restarted once after updating.
- Not yet tested: opening apps and web pages behind your windows, searching with Claude, and searching with a real Ollama model.

**New in 0.3.4: push to talk**
- Hold F8 in any app, speak, and let go to send. All you said while holding it becomes one message.
- To change the key, open **...** and click the key next to **Push to talk**. Key combinations and the side buttons of a mouse work too.
- The key keeps its usual job in the app you are in, so pick one you do not need there. Not yet tested inside games.

**Fixed in 0.3.3**
- The menu that opens when you hold the icon was cut off at both ends while the text box was closed. It now shows in full.

**New in 0.3.2: it thinks while it works**
- While it holds a key, or does anything else that takes longer than 1.5 seconds, the model keeps looking at the screen and thinking. If something better comes up, it lets go and does that instead. Changing its mind takes a few seconds, and the extra screenshots use up more of your plan.

**New in 0.3.1: cut in at any time**
- Type or say something while Paraglide holds a key or works through its steps. It lets go at once and does what you said.

**New in 0.3.0: fast reactions**
- Paraglide can watch the screen by itself and react in about a tenth of a second, for example to click moving targets in a game.
- It keeps seeing the screen while it works, and can change its plan halfway.

**New in 0.3.0: speed mode**
- Hold the icon and slide down onto the lightning bolt. Every model then thinks as little as it can. Expect more mistakes on hard tasks.

**Also new in 0.3.0**
- ChatGPT starts sooner and uses OpenAI's Fast option. With some models that uses up your plan's limits sooner.
- Paraglide has its own icon, which stays when you pin it to the taskbar.

**Good to know**
- Coming up with a new plan still takes the model a second or more. Only what it is already watching for is that fast.
- Restart the Claude and ChatGPT apps after updating, if you use Paraglide through them.
- Windows may say the publisher is unknown, because the file is not signed. The first start can take a minute or more while a virus scanner checks it.
- Your antivirus may block the file at first, because it is new and not signed. Norton 360 blocked the 0.3.0 and 0.3.1 downloads with "Access is denied" while its lab analysed them. If that happens, wait for the result and try again. You can also build it yourself from the source code.
- Fast reactions were tested with ChatGPT, not yet with Claude or Ollama. Please report problems.
- Voice recognition needs a separate download. The README has the steps.
- Windows 10 or 11, 64-bit.
