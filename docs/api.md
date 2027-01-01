# Piuma API

Other programs on your computer can read your chats, send messages, make phone calls and get a request whenever something happens. It covers every WhatsApp, Telegram and Tacitus account linked to Piuma.

It's off by default. Turn it on in Settings, under "AI and programs", and copy the key from there. Piuma has to be open.

```sh
KEY="paste the key here"
curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/accounts
```

The API answers only on this computer (`127.0.0.1`), only with the key, and never to web pages. Anyone with the key can read and send your messages, and call people as you: keep it like a password. "Change the key" in Settings makes the old one stop working right away.

## Send a message

Find the chat first. Every other call needs its `account` and its `id`.

```sh
curl -H "Authorization: Bearer $KEY" "http://127.0.0.1:48426/v1/chats?search=anna"

curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/messages \
  -d '{"account": "wa-1", "chat": "393331234567@s.whatsapp.net", "text": "On my way"}'
```

The answer is `{"id": "…", "status": "pending"}`: the message is in Piuma's queue. It goes out right away, or by itself when the network is back, so don't send it again. To know what happened, wait for a `message.sent` or `message.failed` event, or read the message with `GET /v1/messages?account=…&chat=…&id=…`.

| Field | |
| --- | --- |
| `account`, `chat` | Required |
| `text` | The message, or the caption of the file |
| `file` | Full path of a file on this computer |
| `voice` | Path of an audio file to send as a voice message. Piuma converts MP3, WAV, M4A and OGG by itself |
| `sticker` | Path of an image, a GIF or a video to turn into a sticker. Of a moving one, Piuma uses the first 5 seconds. WhatsApp only |
| `sound` | Only with `sticker`: path of an audio file the sticker plays when tapped, up to 10 seconds. A video brings its own sound; `false` leaves it out |
| `contact` | A person's phone number, to send as a contact card. WhatsApp only |
| `as_document` | `true` sends a photo or video as a document |
| `view_once` | With `true`, a photo or video can be seen just once. WhatsApp only |
| `reply_to` | Id of the message to reply to |
| `mentions` | In groups, a list of names or ids from `/v1/people`. Names missing from the text are added at the start. `"all"` tags everyone on WhatsApp, where the group allows it |

A message carries only one of `file`, `voice`, `sticker` and `contact`.

If a name matches nobody, or more than one person, nothing is sent and you get an error.

Telegram gives a message its final id only once it's sent. The event then carries both `message.id` and `previous_id`; for a day you can still use the first one.

## A voice message with a generated voice

Piuma doesn't generate voices: it takes the audio from a service that does. With ElevenLabs, for example:

```sh
curl "https://api.elevenlabs.io/v1/text-to-speech/$VOICE_ID" \
  -H "xi-api-key: $ELEVENLABS_API_KEY" -H "Content-Type: application/json" \
  -d '{"text": "Hi, I will be there at eight"}' -o /tmp/voice.mp3

curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/messages \
  -d '{"account": "wa-1", "chat": "393331234567@s.whatsapp.net", "voice": "/tmp/voice.mp3"}'
```

Any other service works, including one that runs on this computer: Piuma only needs the file.

## Everything else

`GET` calls take their values in the address, `POST` calls in a JSON object. Lists accept `limit` (up to 500).

| Call | |
| --- | --- |
| `GET /v1/accounts` | Linked accounts, and whether they're connected |
| `GET /v1/chats` | Chats, most recent first. Optional: `account`, `search`, `unread=1` |
| `GET /v1/messages` | Latest messages of a chat, oldest first. With `id`, just that one |
| `GET /v1/search` | Searches `text` in every chat |
| `GET /v1/people` | People in a group |
| `POST /v1/messages` | Sends a message |
| `POST /v1/reactions` | Reacts to message `id` with `emoji`; an empty one removes the reaction |
| `POST /v1/edit` | Changes the `text` of your message `id` |
| `POST /v1/delete` | Deletes your message `id` for everyone |
| `POST /v1/delete-for-me` | Deletes message `id` only for you |
| `POST /v1/forward` | Forwards message `id` to the chats in `to`, a list of ids from the same account |
| `POST /v1/polls` | Sends a poll: `question`, `options` (2 to 12) and `multiple`. WhatsApp only |
| `POST /v1/votes` | Votes for `options` in poll `id`; an empty list removes the vote. WhatsApp only |
| `POST /v1/star` | Stars message `id`; `on: false` removes the star. WhatsApp only |
| `POST /v1/pin` | Pins message `id` in the chat; with `"on": false`, unpins it |
| `POST /v1/retry` | Tries to send message `id` again, if it didn't go out |
| `POST /v1/download` | Downloads the file of message `id` and says where it is. A sticker with sound also has `sound`, the path of its audio |
| `POST /v1/typing` | Shows that you're typing; `on: false` stops |
| `POST /v1/read` | Marks a chat as read |
| `POST /v1/chats` | Finds a person by number (`phone`) and gets the chat ready. WhatsApp only |
| `POST /v1/chats/settings` | Changes a chat: `pinned`, `archived`, `unread`, `blocked`, `muted` (`true`, `false` or how many hours) and, on WhatsApp, `disappearing` (seconds) |
| `POST /v1/chats/clear` | Empties a chat |
| `POST /v1/chats/delete` | Deletes a chat |
| `POST /v1/contacts` | Saves a contact: `first_name`, `last_name` and `phone`, or `chat` on Telegram |
| `POST /v1/statuses` | Posts a WhatsApp status: `text`, or `file` with `text` as the caption |
| `POST /v1/groups` | Creates a group with `name` and `people`, a list of numbers. WhatsApp only |
| `POST /v1/groups/settings` | Changes `name`, `description`, `only_admins_write`, `only_admins_edit` |
| `POST /v1/groups/people` | Changes the people: lists `add`, `remove`, `promote` and `demote` |
| `POST /v1/groups/invite` | The invite link; `reset: true` creates a new one and cancels the old |
| `POST /v1/groups/join` | Joins a group from its `link`. WhatsApp only |
| `POST /v1/groups/leave` | Leaves the group |

Reading messages from here doesn't mark them as read. Reactions, edits, deletions for everyone and reads answer `{"accepted": true}` as soon as Piuma takes them; if the network then refuses, Piuma shows the error in its window. The others wait for the network: they answer `{"done": true}`, or the new chat, only once it worked, and the error otherwise. View-once messages never show their content.

Errors look like `{"error": "chat not found"}`, with the matching HTTP code: 400 for a bad request, 401 for a wrong key, 404 when something doesn't exist, 409 when it can't be done as asked, 503 when the account isn't connected, 504 when the network doesn't answer in time.

## Calls

WhatsApp and Tacitus. One call at a time.

| Call | |
| --- | --- |
| `GET /v1/calls` | The current call. `state` is `incoming`, `connecting`, `calling`, `ringing`, `talking` or `none` |
| `POST /v1/calls` | Calls a chat, a person or a group. Optional: `agent`, `video`, `link` (WhatsApp groups only) |
| `POST /v1/calls/answer` | Answers the incoming one. Optional: `agent`, `camera` |
| `POST /v1/calls/end` | Hangs up, or declines. An agent finishes its sentence first, unless you pass `now: true` |
| `POST /v1/calls/mute` | Turns off the microphone, or the agent's voice; `on: false` turns it back on |
| `POST /v1/calls/agent` | Hands a call already started to an agent; `on: false` gives it back to the person |
| `POST /v1/calls/say` | Plays the audio file `file`. Answers with the seconds still to be said. `stop: true` drops what was left |
| `GET /v1/calls/listen` | Waits for a sentence and returns it as `text`, up to `wait` seconds (25 at most). Needs transcription turned on in Piuma |
| `GET /v1/calls/audio` | The other person's voice, live, for as long as the call lasts |
| `POST /v1/calls/audio` | The agent's voice, live or in pieces |

With `agent: true` the microphone and speakers aren't used: your program speaks. Audio is 16-bit PCM, little endian, mono, 16000 Hz, with no header. The call window keeps a button to take over.

For a simple exchange, `say` and `listen` are enough:

```sh
curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/calls \
  -d '{"account": "wa-1", "chat": "393331234567@s.whatsapp.net", "agent": true}'
curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/calls/say -d '{"file": "/tmp/voice.mp3"}'
curl -H "Authorization: Bearer $KEY" "http://127.0.0.1:48426/v1/calls/listen?wait=20"
curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/calls/end -d '{}'
```

For a real conversation, where people can interrupt each other, use live audio. [This program](https://github.com/FlamelP/piuma/blob/main/docs/examples/elevenlabs_call.py) connects a Piuma call to an ElevenLabs agent; with another service, only the part that talks to it changes.

Whoever answers must know right away that they're talking to an AI, and in many countries the law requires it. Don't imitate a real person's voice without their permission.

## Webhooks: get a call for every event

Add an address in Settings, or from a program:

```sh
curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/webhooks \
  -d '{"url": "http://localhost:3000/piuma", "events": ["message.received"]}'
```

Leave out `events` to get them all. The answer includes the `secret` used for signatures; you can also copy it from Settings. Messages must not travel in the clear, so the address has to start with `https://`, unless it's on this computer.

Piuma sends a `POST` like this one:

```json
{
  "id": 42,
  "type": "message.received",
  "time": "2026-12-25T18:00:00Z",
  "account": "wa-1",
  "chat": {"account": "wa-1", "id": "393331234567@s.whatsapp.net", "name": "Anna", "network": "whatsapp", "group": false},
  "message": {
    "id": "3EB0…", "time": "2026-12-25T18:00:00Z", "from_me": false, "type": "text", "text": "Are you there?",
    "sender": {"id": "393331234567@s.whatsapp.net", "name": "Anna"}
  }
}
```

| Event | |
| --- | --- |
| `message.received` | Someone wrote to you |
| `message.sent` | One of your messages went out, from Piuma or from your phone |
| `message.delivered`, `message.read` | The recipient got it, or read it |
| `message.failed` | It couldn't be sent |
| `message.edited`, `message.deleted` | A message changed, or was deleted for everyone |
| `reaction` | Someone else reacted. `reaction` holds the emoji and who sent it. On Telegram, only for your own messages |
| `call.incoming`, `call.answered`, `call.ended` | A call comes in, starts or ends. `video` says whether it's a video call |

Answer with any 2xx code within 10 seconds. Otherwise Piuma tries again, less and less often, for up to a day; events arrive in order, so the next ones wait. After a lost answer the same event can arrive twice: compare the `id`.

To check that a call really comes from Piuma, compute the HMAC-SHA256 of the raw body with the webhook's secret and compare it with the `X-Piuma-Signature` header:

```python
import hashlib, hmac

def genuine(secret: str, body: bytes, signature: str) -> bool:
    expected = "sha256=" + hmac.new(secret.encode(), body, hashlib.sha256).hexdigest()
    return hmac.compare_digest(expected, signature)
```

`GET /v1/webhooks` lists them, `DELETE /v1/webhooks?id=…` removes one.

## Without webhooks

A program that can't receive calls can ask. `wait` keeps the request open, up to 60 seconds, until something happens:

```sh
curl -H "Authorization: Bearer $KEY" "http://127.0.0.1:48426/v1/events?after=0&wait=30"
```

Pass the `next` value you receive as `after` in the following request. Without `after` you only get what happens from now on. Events are kept for a day, and erased when you turn the API off.

## Before you automate

- WhatsApp and Telegram can block accounts that send bulk or unwanted messages. Write only to people who expect it.
- If your program replies by itself, act only on `message.received`, or it may end up answering itself.
- Telegram's API terms don't allow using its data to train or feed AI models. Piuma's MCP server leaves Telegram out for this reason: don't use the API to work around it.
