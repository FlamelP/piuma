<p align="center"><img src="docs/icon.png" width="112" alt="Piuma icon"></p>

# Piuma

A lightweight desktop app for macOS, Windows and Linux that keeps several WhatsApp, Telegram and Tacitus accounts in one window. Written in Rust, with no web view inside.

[Leggi in italiano](README.it.md)

![Piuma with an invented conversation](docs/chat.png)

> **Piuma is unofficial.** It uses the Telegram API and is part of the Telegram ecosystem, but it isn't made or endorsed by Telegram, WhatsApp or Meta. Using an unofficial client may break WhatsApp's terms and could get your account suspended. Read [Risks](#risks) before you link an account you can't afford to lose.

## What it does

- Several WhatsApp, Telegram and [Tacitus](https://github.com/ethos-adamas/tacitus) accounts at once, each with its own colour, so you always know which one you're writing from
- Sign in to both by scanning a QR code
- Reconnects by itself after sleep or a lost connection, and fetches the messages you missed
- Messages written offline wait and go out by themselves when you're back online. After a day, or if they're rejected, you decide whether to try again
- Emoji by name: type `:sad` or `:pizza` and pick from the list
- Reactions, with who sent each one and an alert when someone reacts to your message
- Bold, italic, strikethrough, code, lists and quotes: from the keyboard, the `Aa` button, or by selecting what you're writing. They work on both WhatsApp and Telegram
- Select message text, even just part of it
- Chats with an unsent draft stay at the top of the list, below pinned ones
- Save contacts with first and last name: they reach your phone and other devices too. You don't need to save a WhatsApp number to write to it
- Replies, edits, mentions, polls, stickers with or without sound, GIFs, voice messages, photos and videos
- Search across all of Telegram, and link previews for every site
- Group details: people, permissions, shared media, communities, who read your message (WhatsApp)
- When your messages were read and when people were last seen, unless they hide it. WhatsApp only shares last seen if you also show when you're online while using Piuma, which you can turn on in Settings
- WhatsApp voice calls with echo cancellation and experimental video calls
- Tacitus voice and video calls, one to one and in groups, encrypted end to end, with screen sharing and a volume for each person. Sharing your screen needs macOS 14 on a Mac, and PipeWire on Linux
- The rest of Tacitus: pinned messages, profile photo and username, notes to yourself, and a link or QR code to add you. Pinned chats, archived chats and muted groups match across your devices
- A contact's first Tacitus photos and videos wait for your OK, and you can block all files from one person or from everyone
- A green dot marks who is online, in the chat list and among the people in a group. On WhatsApp it only works for the chat you have open, and only if you show yourself online too
- Choose your microphone, speakers and camera, even during a call. Without a microphone you can still listen. You're asked for permission before the first call: by the system on macOS, by Piuma on Windows and Linux. If the system blocks access, Piuma tells you where to allow it
- Built-in video player for H.264 video in MP4, MOV and M4V files on Windows and Linux
- Click any photo or profile picture to zoom in
- A filter that shows only unread chats
- As many pinned chats as you like, kept only in Piuma
- Updates from inside the app, with one click
- A wallpaper for all chats, or a different one for each
- Voice message transcription and dictation, done on your computer with [Whisper](https://github.com/ggml-org/whisper.cpp)
- Optional MCP server that lets an AI read your WhatsApp chats and prepare drafts. With three more permissions it can send messages and tidy up chats, send files and voice messages, and make phone calls, speaking in your place. All are off by default, and it can never delete, block or leave groups. Settings has the steps for Claude, Claude Code, ChatGPT, Codex, Gemini CLI, Cursor, VS Code and LM Studio; any other app that runs local MCP servers can use it too
- [Local API](docs/api.md) for your own programs: do everything you do in a chat, get a webhook for every message, and speak in WhatsApp and Tacitus calls, for example with an ElevenLabs voice. The docs can also be read in the app or downloaded. Off by default
- Interface in English and Italian, light and dark

With real accounts linked it uses roughly 110 to 310 MB of memory on macOS, measured on one Apple silicon Mac. It hasn't been measured on Windows or Linux.

## Install

| System | Download |
| --- | --- |
| macOS, Apple silicon and Intel | [Piuma-mac.dmg](https://github.com/FlamelP/piuma/releases/latest/download/Piuma-mac.dmg) |
| Windows 10 and 11, 64-bit | [Piuma-windows-x64.zip](https://github.com/FlamelP/piuma/releases/latest/download/Piuma-windows-x64.zip) |
| Debian, Ubuntu and derivatives, 64-bit | [Piuma-linux-x64.deb](https://github.com/FlamelP/piuma/releases/latest/download/Piuma-linux-x64.deb) |
| Other Linux, 64-bit | [Piuma-linux-x64.tar.gz](https://github.com/FlamelP/piuma/releases/latest/download/Piuma-linux-x64.tar.gz) |

**The macOS version is the one used every day.** The Windows and Linux versions are new: they're built and tested automatically, but nobody has used them with real accounts yet. The Intel Mac build hasn't been tried on an Intel Mac.

The files aren't signed with a paid developer certificate, so the system warns you the first time:

- **macOS:** drag Piuma to Applications and open it. When macOS blocks it, go to System Settings, Privacy & Security, and press Open Anyway.
- **Windows:** extract the whole folder and open `Piuma.exe`. If SmartScreen appears, press More info, then Run anyway.
- **Linux:** install the package with `sudo apt install ./Piuma-linux-x64.deb`, or extract the archive and run `./piuma`.

If you'd rather not trust a download, compare it with `SHA256SUMS.txt` on the [release page](https://github.com/FlamelP/piuma/releases/latest) or build it yourself.

From 0.4.2 on, Piuma updates itself: it asks GitHub twice a day whether a new version is out, and installs it when you press Update. It checks each file against `SHA256SUMS.txt` first. On Debian and Ubuntu the system asks for your password. You can turn the check off in Settings.

### Optional extras

- **Transcription** takes one button: press "Turn on transcription" in Settings, or "Transcribe" on a voice message. Piuma downloads the model once (574 MB). [whisper.cpp](https://github.com/ggml-org/whisper.cpp) already comes with the downloads. On Windows, Linux and Intel Macs it needs a processor with AVX2, which most have had since 2015.
- **On Windows and Linux**, Piuma plays WhatsApp GIFs directly. Add FFmpeg to your PATH to play music in formats other than M4A, send GIF files, or save voice messages as M4A. Run `ffmpeg -version` in a terminal to check the installation. [Download FFmpeg](https://ffmpeg.org/download.html)

Closing the window on Windows or Linux quits Piuma. Minimise it to keep receiving messages.

### Build it yourself

You need a recent [Rust](https://rustup.rs). On macOS, `./crea-app.sh` builds Piuma and puts it in `/Applications`; if you have `cmake`, it builds Whisper too. Elsewhere, `pacchetti/whisper.sh` builds Whisper, and `whisper-cli` goes next to Piuma or on your PATH. On Windows and Linux:

```sh
git clone https://github.com/FlamelP/piuma.git
cd piuma
cargo build --release
```

Install NASM to speed up H.264. On Debian and Ubuntu also install `libasound2-dev`, `libwayland-dev`, and `libclang-dev`. For colour emoji, put `NotoColorEmoji.ttf` next to the program or install `fonts-noto-color-emoji`.

To look around with invented chats and no account, add `--demo`:

```sh
cargo run --release -- --demo
```

## Link your accounts

**WhatsApp:** press +, choose WhatsApp, and scan the code from your phone under Settings, Linked devices.

**Telegram:** Telegram asks every app for its own key, so Piuma doesn't include one.

1. Sign in at [my.telegram.org](https://my.telegram.org) and open "API development tools".
2. Create an app with any name.
3. In Piuma press +, choose Telegram, and paste `api_id` and `api_hash`. You do this once.
4. Scan the QR code from your phone under Settings, Devices.

Keep the key to yourself: it's tied to your Telegram account.

**Tacitus:** press +, choose Tacitus, confirm the server address and pick a username. Your Tacitus ID is then in the account's settings: give it to people who want to write to you, or paste theirs into a new chat. If you already use Tacitus in a browser, choose "Already on Tacitus? Link your identity" instead: Piuma shows a code to approve there, under Dispositivi, then copies your contacts, groups and messages and stays in step with the browser. Older photos and files open while the browser is open too. An identity created in Piuma exists only on this computer, in Piuma's own archive: if you remove the account or lose the computer, it can't be recovered. Your first message from Piuma to each contact goes out when you are both online: that is when Tacitus sets up the encryption for a new device. In a group one person online is enough, and Piuma sends the message again to the others when they come online.

## Your data

Piuma talks directly to WhatsApp, Telegram and the Tacitus server you choose. There's no Piuma server, no account and no analytics. Chats, session keys and downloaded files stay on your computer, in a folder for your user only:

- macOS: `~/Library/Application Support/Piuma`
- Windows: `%APPDATA%\Piuma`
- Linux: `~/.local/share/Piuma`

Piuma doesn't encrypt them, so turn on disk encryption (FileVault, BitLocker or LUKS).

Other sites are contacted only for these features:

| Feature | Site |
| --- | --- |
| Previews of links you write | the linked site |
| Previews of links you receive | the linked site, unless you limit it to YouTube and Vimeo in Settings. Links that look personal, such as confirmations and invites, are never opened |
| Tacitus calls | the device of the person you're talking to, which sees your network address, or the relay of your Tacitus server |
| GIF search | GIPHY, with your own key |
| Whisper model download | Hugging Face |
| Checking for and downloading updates | GitHub |

## Risks

- **WhatsApp** has no public API for personal accounts. Piuma relies on [whatsapp-rust](https://crates.io/crates/whatsapp-rust), and its authors warn that accounts can be suspended.
- **Telegram** allows third-party apps that follow its [API terms](https://core.telegram.org/api/terms), and watches accounts that use them. Spam or bulk messages can get you banned for good.
- Piuma shows Telegram's official ads in channels and bots, among global search results and over channel videos, because its terms require it. Telegram picks the ads and gets the money; Piuma earns nothing.
- On Telegram, Piuma always reports read, typing and online status, doesn't keep self-destructing photos and videos, and doesn't give chats to AIs, because the terms require it.
- **Search all of Telegram** starts only when you ask for it: until then, what you type in the search field stays on your computer.

## Not there yet

- Telegram calls
- Sharing your screen in WhatsApp calls, and moving a Tacitus call from one of your devices to another
- Tacitus calls on networks that block UDP
- Adding other devices to a Tacitus identity created in Piuma
- WhatsApp group calls on accounts where WhatsApp hasn't enabled them for computers
- Telegram Premium's custom emoji in reactions: ✨ appears in their place
- Signed and notarised builds
- On Windows and Linux: replying from a notification

## Development

```sh
cargo test
```

To release a version, change `version` in `Cargo.toml` and the notes in `pacchetti/note.md`, then run the `eseguibili` workflow on `main` with `pubblica` ticked. It leaves a draft release: installed copies see it once you publish it.

Code comments and test names are in Italian. Interface text lives next to its translation in the `t!` and `tf!` macros, defined in `src/lang.rs`.

## Licence

[MIT](LICENSE). WhatsApp and Telegram are trademarks of their owners.

Tacitus support uses the [Tacitus](https://github.com/ethos-adamas/tacitus) protocol library, included with its author's permission. It belongs to its author and isn't covered by the MIT licence.
