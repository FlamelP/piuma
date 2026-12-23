<p align="center"><img src="docs/icon.png" width="112" alt="Piuma icon"></p>

# Piuma

A lightweight macOS app that keeps several WhatsApp and Telegram accounts in one window. Written in Rust, with no web view inside.

[Leggi in italiano](README.it.md)

![Piuma with an invented conversation](docs/chat.png)

> **Piuma is unofficial.** It uses the Telegram API and is part of the Telegram ecosystem, but it isn't made or endorsed by Telegram, WhatsApp or Meta. Using an unofficial client may break WhatsApp's terms and could get your account suspended. Read [Risks](#risks) before you link an account you can't afford to lose.

## What it does

- Several WhatsApp and Telegram accounts at once, each with its own colour, so you always know which one you're writing from
- Sign in to both by scanning a QR code
- Replies, reactions, edits, mentions, polls, stickers, GIFs, voice messages, photos and videos
- Group details: people, permissions, shared media, communities, who read your message (WhatsApp)
- WhatsApp voice and video calls (experimental)
- A wallpaper for all chats, or a different one for each
- Voice message transcription and dictation, done on your Mac with [Whisper](https://github.com/ggml-org/whisper.cpp)
- Optional MCP server that lets an AI read your WhatsApp chats and prepare drafts. It's off by default and can't send anything
- Interface in English and Italian, light and dark

With real accounts linked it uses roughly 110 to 270 MB of memory, measured on one Apple silicon Mac.

## Install

There's no ready-made download yet, so you build it yourself. You need an Apple silicon Mac, a recent [Rust](https://rustup.rs) and the Xcode command line tools. It has only been tested on macOS 26.

```sh
git clone https://github.com/FlamelP/piuma.git
cd piuma
./crea-app.sh
```

The script builds Piuma and puts it in `/Applications`. The app is signed only for your Mac, so macOS may ask for microphone, camera and notification permissions again after an update.

To look around with invented chats and no account:

```sh
cargo run --release -- --demo
```

For transcription, also run `brew install whisper-cpp`, then download the model from Piuma's settings (574 MB).

## Link your accounts

**WhatsApp:** press +, choose WhatsApp, and scan the code from your phone under Settings, Linked devices.

**Telegram:** Telegram asks every app for its own key, so Piuma doesn't include one.

1. Sign in at [my.telegram.org](https://my.telegram.org) and open "API development tools".
2. Create an app with any name.
3. In Piuma press +, choose Telegram, and paste `api_id` and `api_hash`. You do this once.
4. Scan the QR code from your phone under Settings, Devices.

Keep the key to yourself: it's tied to your Telegram account.

## Your data

Piuma talks directly to WhatsApp and Telegram. There's no Piuma server, no account and no analytics. Chats, session keys and downloaded files stay in `~/Library/Application Support/Piuma`, in a folder only your user can read. They aren't encrypted by Piuma, so use FileVault.

Other sites are contacted only for these features:

| Feature | Site |
| --- | --- |
| Previews of links you write | the linked site |
| Previews of links you receive | YouTube and Vimeo only |
| GIF search | GIPHY, with your own key |
| Whisper model download | Hugging Face |

## Risks

- **WhatsApp** has no public API for personal accounts. Piuma relies on [whatsapp-rust](https://crates.io/crates/whatsapp-rust), and its authors warn that accounts can be suspended.
- **Telegram** allows third-party apps that follow its [API terms](https://core.telegram.org/api/terms), and watches accounts that use them. Spam or bulk messages can get you banned for good.
- On Telegram, Piuma always reports read, typing and online status, doesn't keep self-destructing photos and videos, and doesn't give chats to AIs, because the terms require it.
- **Known gap:** Telegram's terms ask apps that show channels to support its sponsored messages. Piuma doesn't yet.

## Not there yet

- Telegram calls
- WhatsApp group calls on accounts where WhatsApp hasn't enabled them for computers
- Notarised builds, Intel Macs, other systems

## Development

```sh
cargo test
```

Code comments and test names are in Italian. Interface text lives next to its translation in the `t!` and `tf!` macros, defined in `src/lang.rs`.

## Licence

[MIT](LICENSE). WhatsApp and Telegram are trademarks of their owners.
