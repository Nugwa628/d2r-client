# Clanker

`clanker` is a bundled mod that connects Codex or Claude to the running game by chat or voice. It brings no game
knowledge of its own: other mods give it tools, prompts and instructions. [Theorycrafter](theorycrafter.md) needs it
and is the first mod that uses it.

It is off by default. Turn it on with `Esc` -> **Mods** -> **Clanker**, or turn on a mod that needs it.
Turning it off ends the conversation, a running answer and a running recording, and closes the access for programs.


## Talking to it

- **In the game chat**: type a line that starts with `?`.
- **In its window**: press **Ctrl+Shift+A**. The Chat tab lists the talks your mods offer, grouped by mod. A click
  starts a new conversation with that mod's instructions. Some leave the first sentence for you to finish.
- **By voice**: hold **Ctrl+Shift+T** and speak.
- **With a mod's own buttons**: beside the inventory, on the game screen, in the mod's window, or with its hotkey.

Change both hotkeys in `Esc` -> **Options** -> **Controls**. The Settings tab lists which tools and talks each mod
offers.

## Programs and logins

It runs the command line program you already use, with your subscription login:

| | Codex | Claude |
| --- | --- | --- |
| Program | `codex` (`codex app-server`) | `claude` |
| Login | `codex login` | `claude` -> `/login` |
| Text | yes | yes |
| Voice | Codex or Whisper writes down the words | Codex or Whisper writes down the words, Claude answers |

API keys in the environment are not passed on unless you allow it in the settings. Clanker gets the
tools of your mods and nothing else: no shell, no files, none of your own MCP servers.

## Voice

Hold **Ctrl+Shift+T** and speak. The words appear in the middle of the screen. Names of items, monsters, skills and
areas that were misheard are put right and shown in gold, with the heard wording below.
The Voice tab chooses who writes down the words:

| Choice | Words appear | Needs |
| --- | --- | --- |
| Codex, while you speak (default on Windows) | about half a second behind your voice | Windows, a Codex login |
| Codex, after you speak | after you let go of the key | Windows or macOS, a Codex login |
| Whisper on this computer | with a fast processor or graphics card while you speak, else after it | the downloads below |

The first choice uses the realtime connection of `codex app-server`, which Codex marks as experimental. If it
fails, the recording is sent the second way and a note says so. Whisper keeps your voice on your computer. The
written words still go to the program you chose.

More options on the same tab:

- **Show me the words before they are sent**: change them, then Enter sends and Escape drops them.
- **Put misheard game names right**: switch it off to send exactly what was heard.
- **Try it**: while the Voice tab is open, spoken words are shown and not sent.

### Whisper downloads

Nothing is downloaded until you click Download. Each file is checked against its known SHA-256. Programs come from
the [whisper.cpp releases](https://github.com/ggml-org/whisper.cpp/releases/tag/b5907) (MIT licence), models from
[ggerganov/whisper.cpp](https://huggingface.co/ggerganov/whisper.cpp) on Hugging Face.

| Program | Download | On the disk |
| --- | --- | --- |
| Processor | 9.2 MB | 23 MB |
| NVIDIA graphics card, with NVIDIA's CUDA files | 736 MB | 1.3 GB |

| Model | Download |
| --- | --- |
| Tiny | 78 MB |
| Base | 148 MB |
| Small, compressed | 190 MB |
| Small | 488 MB |
| Medium, compressed | 539 MB |
| Large turbo, compressed | 574 MB |
| Large turbo, less compressed | 874 MB |
| Large turbo | 1.6 GB |
| Large | 3.1 GB |

There is no official build for AMD or Intel graphics cards. Choose "My own" and enter the path of a
`whisper-server` you built, for example with Vulkan.

**Other models**: enter `owner/repository`, a Hugging Face link or the path of a `.bin` file in the ggml format of
whisper.cpp. Models that ask for a login need a Hugging Face token. It is stored encrypted for your Windows account
and sent only to `huggingface.co`.

### Claude Desktop's Quick write

Claude Desktop can [type what you say into any program](https://claude.com/changelog/dictate-with-quick-write).
Clanker cannot start it or read from it. If the words end up on the clipboard, paste them on the Chat tab with
Ctrl+V. "Copy game names" on the Voice tab copies names for its list of words to recognize.

## The MCP server

Clanker reaches the game through an MCP server on `127.0.0.1` with a random port and a token. To connect
another program, set a port on the Settings tab. The same tab shows the address; the token is in
`mcp-token.txt` in the mod's settings directory.

A message belongs to the game in which you wrote or spoke it. When that game ends before the answer is finished, tools
that need a private local game refuse, even if the next game runs already. Ask again there; the conversation goes on.

Tool names are the mod's id, `_` and the tool's own name, for example `theorycrafter_search`. The list changes as
mods are switched on and off.

## For mod authors

### Tools and talks in `mod.toml`

Any mod can have a `[clanker]` section, also one without code. A mistake in it is shown on
the mod in the Mods panel, and the rest of the mod still works.

```toml
id = "kill-counter"
side = "client"
wasm_module = "mod.wasm"
dependencies = ["clanker"]

[clanker]
instructions = "Told to Clanker in every conversation."
words = ["Names", "for the speech recognizer"]

[[clanker.tools]]
name = "set_goal"
description = "What it does and when to use it. Clanker chooses tools by this text."
writes = true      # changes the character or the game (default: false)
online = true      # also works outside a private local game (default: false)
parameters.goal = { type = "integer", description = "The number of kills", minimum = 0 }
parameters.restart = { type = "boolean", optional = true }

[[clanker.prompts]]
id = "goal"
title = "Set a hunting goal"
description = "Shown below the title"
text = "My goal for this hunt: "              # the first message; {name} is a value of the launch
instructions = "Told only in this talk."
send = false       # waits in the input field for the player (default: true)
chat = true        # a button on the Chat tab (default: true)
inventory = true   # a button beside the open inventory (default: false)
screen = true      # a button on the game screen (default: false)
hotkey = "Ctrl+F9" # optional default key, listed in Options > Controls
```

Parameter types are `string`, `integer`, `number`, `boolean`, `array` and `object`; other JSON schema keys such as
`enum` are passed on. The client checks names, presence, types and `enum` before it calls the mod. Limits: 64 tools
and 32 prompts for each mod, 50 bytes for a tool's name together with the mod's id.

With `dependencies = ["clanker"]` the Mods panel switches Clanker on with your mod and your mod off with
Clanker. Leave it out if your mod is useful without it. The local game server has no Clanker, so a mod with
`side = "both"` must leave it out.

A mod's own commands can have keys too, without Clanker: see
[Hotkeys](modding.md#hotkeys-hotkeys).

### Carrying out tools from Wasm

A tool call dispatches the hook `mod:<mod id>.clanker`, with dots of the id written as `-`. `hook` in a tool's
table names another one. The payload is `{"tool": "set_goal", "arguments": {"goal": 50}}`. Add `"result"` with any
JSON value, or `"error"` with a text that helps Clanker to do it right.

The Rust SDK has this ready:

```rust
fn init(app: &mut ModApp) {
    clanker::listen("kill-counter");
}

fn run(call: &Call) -> Result<Json, String> {
    match call.tool.as_str() {
        "set_goal" => { /* call.number("goal") */ Ok(Json::object([("saved", true.into())])) }
        other => Err(format!("unknown tool {other}")),
    }
}

export_wasm_mod!(init);
export_clanker_tools!(run);
```

[`mods/sdk/examples/rust-clanker-tools`](../mods/sdk/examples/rust-clanker-tools/) is a complete mod.

### Starting a talk from your own button

A hook opens an editable draft, even when the prompt has `send = true`. The player sends it with Enter or Send.
Acceptance means the draft was queued. Buttons and hotkeys still follow the prompt's send setting.

Dispatch `mod:clanker.ask` with `{"mod": "kill-counter", "prompt": "goal", "values": {"name": "text"}}`. The
answer has `"accepted": true` or an `"error"`. In the Rust SDK: `clanker::ask("kill-counter", "goal", &[])`. Ask
once for each click: other languages must pass an output buffer at once, because a call that only asks for the
length opens the talk too.

### Native plugins

Register in `on_enable` and remove in `on_disable`; `launch` starts a talk:

```rust
use crate::mods::clanker::{extensions::{Extension, Runner, Tool, extensions}, launch};

extensions().register(MOD_ID, Extension { title: "My Mod".into(), tools, ..Default::default() });
extensions().remove(MOD_ID);
launch(MOD_ID, "item", &HashMap::from([("item".into(), text)]))?;
```

Prompts of a native plugin may stay in its `mod.toml`. `src/mods/theorycrafter.rs` shows both.
