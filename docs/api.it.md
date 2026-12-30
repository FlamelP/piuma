# API di Piuma

Gli altri programmi sul tuo computer possono leggere le chat, inviare messaggi ed essere chiamati ogni volta che succede qualcosa. Vale per tutti gli account WhatsApp e Telegram collegati a Piuma.

All'inizio è spenta. Si accende nelle Impostazioni, in "AI e programmi", e da lì si copia anche la chiave. Piuma deve essere aperta.

```sh
KEY="incolla qui la chiave"
curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/accounts
```

L'API risponde solo su questo computer (`127.0.0.1`), solo a chi ha la chiave e mai alle pagine web. Chi ha la chiave può leggere e inviare i tuoi messaggi: trattala come una password. "Cambia la chiave", nelle Impostazioni, annulla subito quella di prima.

## Inviare un messaggio

Prima si trova la chat. Tutte le altre chiamate vogliono il suo `account` e il suo `id`.

```sh
curl -H "Authorization: Bearer $KEY" "http://127.0.0.1:48426/v1/chats?search=anna"

curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/messages \
  -d '{"account": "wa-1", "chat": "393331234567@s.whatsapp.net", "text": "Arrivo"}'
```

La risposta è `{"id": "…", "status": "pending"}`: il messaggio è nella coda di Piuma. Parte subito, o da solo quando torna la rete, quindi non va inviato di nuovo. Per sapere com'è andata si aspetta l'evento `message.sent` o `message.failed`, oppure si rilegge il messaggio con `GET /v1/messages?account=…&chat=…&id=…`.

| Campo | |
| --- | --- |
| `account`, `chat` | Obbligatori |
| `text` | Il messaggio, o la didascalia del file |
| `file` | Percorso completo di un file su questo computer |
| `as_document` | Con `true` una foto o un video partono come documento |
| `reply_to` | Id del messaggio a cui rispondere |
| `mentions` | Nei gruppi, un elenco di nomi o di id presi da `/v1/people`. I nomi che mancano nel testo si aggiungono all'inizio. `"all"` tagga tutti su WhatsApp, se il gruppo lo permette |

Se un nome non corrisponde a nessuno, o a più persone, non parte niente e arriva un errore.

Telegram dà a un messaggio l'id definitivo solo dopo l'invio. In quel caso l'evento contiene sia `message.id` sia `previous_id`; per un giorno si può ancora usare il primo.

## Tutto il resto

Le chiamate `GET` prendono i valori dall'indirizzo, le `POST` da un oggetto JSON. Gli elenchi accettano `limit` (fino a 500).

| Chiamata | |
| --- | --- |
| `GET /v1/accounts` | Gli account collegati, e se sono connessi |
| `GET /v1/chats` | Le chat, dalla più recente. Facoltativi: `account`, `search`, `unread=1` |
| `GET /v1/messages` | Gli ultimi messaggi di una chat, dal più vecchio. Con `id`, solo quello |
| `GET /v1/search` | Cerca `text` in tutte le chat |
| `GET /v1/people` | Le persone di un gruppo |
| `POST /v1/messages` | Invia un messaggio |
| `POST /v1/reactions` | Reagisce al messaggio `id` con `emoji`; vuota, toglie la reazione |
| `POST /v1/edit` | Cambia il testo (`text`) del tuo messaggio `id` |
| `POST /v1/delete` | Elimina per tutti il tuo messaggio `id` |
| `POST /v1/read` | Segna una chat come letta |

Leggere i messaggi da qui non li segna come letti. Reazioni, modifiche, eliminazioni e letture rispondono `{"accepted": true}` appena Piuma le prende in carico; se poi la rete le rifiuta, l'errore compare nella finestra di Piuma. I messaggi da vedere una volta non mostrano mai il contenuto.

Gli errori sono fatti così: `{"error": "chat non trovata"}`, con il codice HTTP adatto: 400 se la richiesta è sbagliata, 401 se la chiave non vale, 404 se qualcosa non esiste, 409 se non si può fare come chiesto, 503 se l'account non è collegato.

## Webhook: una chiamata a ogni evento

L'indirizzo si aggiunge dalle Impostazioni, o da un programma:

```sh
curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/webhooks \
  -d '{"url": "http://localhost:3000/piuma", "events": ["message.received"]}'
```

Senza `events` arrivano tutti. La risposta contiene il `secret` usato per le firme, che si può copiare anche dalle Impostazioni. I messaggi non devono viaggiare in chiaro, quindi l'indirizzo deve cominciare con `https://`, a meno che non sia su questo computer.

Piuma invia una `POST` come questa:

```json
{
  "id": 42,
  "type": "message.received",
  "time": "2026-12-25T18:00:00Z",
  "account": "wa-1",
  "chat": {"account": "wa-1", "id": "393331234567@s.whatsapp.net", "name": "Anna", "network": "whatsapp", "group": false},
  "message": {
    "id": "3EB0…", "time": "2026-12-25T18:00:00Z", "from_me": false, "type": "text", "text": "Ci sei?",
    "sender": {"id": "393331234567@s.whatsapp.net", "name": "Anna"}
  }
}
```

| Evento | |
| --- | --- |
| `message.received` | Qualcuno ti ha scritto |
| `message.sent` | È partito un tuo messaggio, da Piuma o dal telefono |
| `message.delivered`, `message.read` | È arrivato, o è stato letto |
| `message.failed` | Non si è potuto inviare |
| `message.edited`, `message.deleted` | Un messaggio è cambiato, o è stato eliminato per tutti |
| `reaction` | Un'altra persona ha reagito. `reaction` contiene l'emoji e chi l'ha messa. Su Telegram, solo per i tuoi messaggi |

Va data una risposta 2xx entro 10 secondi. Altrimenti Piuma riprova, sempre più di rado, per un giorno al massimo; gli eventi arrivano in ordine, quindi i successivi aspettano. Se una risposta si perde lo stesso evento può arrivare due volte: basta confrontare l'`id`.

Per controllare che una chiamata venga davvero da Piuma si calcola l'HMAC-SHA256 del corpo ricevuto, così com'è, con il segreto del webhook, e lo si confronta con l'intestazione `X-Piuma-Signature`:

```python
import hashlib, hmac

def genuine(secret: str, body: bytes, signature: str) -> bool:
    expected = "sha256=" + hmac.new(secret.encode(), body, hashlib.sha256).hexdigest()
    return hmac.compare_digest(expected, signature)
```

`GET /v1/webhooks` li elenca, `DELETE /v1/webhooks?id=…` ne toglie uno.

## Senza webhook

Un programma che non può ricevere chiamate può chiedere. `wait` tiene aperta la richiesta, fino a 60 secondi, finché non succede qualcosa:

```sh
curl -H "Authorization: Bearer $KEY" "http://127.0.0.1:48426/v1/events?after=0&wait=30"
```

Il valore `next` ricevuto va passato come `after` nella richiesta seguente. Senza `after` arriva solo ciò che succede da adesso in poi. Gli eventi restano per un giorno, e si cancellano quando spegni l'API.

## Prima di automatizzare

- WhatsApp e Telegram possono bloccare gli account che inviano messaggi in massa o non richiesti. Scrivi solo a chi se lo aspetta.
- Se il tuo programma risponde da solo, reagisci solo a `message.received`, o potrebbe finire per rispondere a se stesso.
- Le regole di Telegram non permettono di usare i suoi dati per addestrare o alimentare modelli di AI. Per questo il server MCP di Piuma lascia fuori Telegram: non usare l'API per aggirarlo.
