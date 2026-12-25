# Piuma API

Other programs on your computer can read your chats, send messages and get a call whenever something happens. It covers every WhatsApp and Telegram account linked to Piuma.

It's off by default. Turn it on in Settings, under "API for other programs", and copy the key from there. Piuma has to be open.

```sh
KEY="paste the key here"
curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/accounts
```

The API answers only on this computer (`127.0.0.1`), only with the key, and never to web pages. Anyone with the key can read and send your messages: keep it like a password. "Change the key" in Settings makes the old one stop working right away.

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
| `as_document` | `true` sends a photo or video as a document |
| `reply_to` | Id of the message to reply to |
| `mentions` | In groups, a list of names or ids from `/v1/people`. Names missing from the text are added at the start. `"all"` tags everyone on WhatsApp, where the group allows it |

If a name matches nobody, or more than one person, nothing is sent and you get an error.

Telegram gives a message its final id only once it's sent. The event then carries both `message.id` and `previous_id`; for a day you can still use the first one.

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
| `POST /v1/read` | Marks a chat as read |

Reading messages from here doesn't mark them as read. Reactions, edits, deletions and reads answer `{"accepted": true}` as soon as Piuma takes them; if the network then refuses, Piuma shows the error in its window. View-once messages never show their content.

Errors look like `{"error": "chat not found"}`, with the matching HTTP code: 400 for a bad request, 401 for a wrong key, 404 when something doesn't exist, 409 when it can't be done as asked, 503 when the account isn't connected.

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
