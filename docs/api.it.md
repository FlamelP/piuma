# API di Piuma

Gli altri programmi sul tuo computer possono leggere le chat, inviare messaggi, telefonare ed essere chiamati ogni volta che succede qualcosa. Vale per tutti gli account WhatsApp, Telegram e Tacitus collegati a Piuma.

All'inizio è spenta. Si accende nelle Impostazioni, in "AI e programmi", e da lì si copia anche la chiave. Piuma deve essere aperta.

```sh
KEY="incolla qui la chiave"
curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/accounts
```

L'API risponde solo su questo computer (`127.0.0.1`), solo a chi ha la chiave e mai alle pagine web. Chi ha la chiave può leggere e inviare i tuoi messaggi, e chiamare a nome tuo: trattala come una password. "Cambia la chiave", nelle Impostazioni, annulla subito quella di prima.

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
| `voice` | Percorso di un audio da inviare come vocale. Piuma converte da sola MP3, WAV, M4A e OGG |
| `sticker` | Percorso di un'immagine, una GIF o un video che diventa uno sticker. Se si muove, Piuma ne usa i primi 5 secondi. Solo WhatsApp |
| `sound` | Solo con `sticker`: percorso di un audio che lo sticker suona quando lo si tocca, fino a 10 secondi. Un video porta il suo suono; con `false` resta muto |
| `contact` | Numero di telefono di una persona, da inviare come contatto. Solo WhatsApp |
| `as_document` | Con `true` una foto o un video partono come documento |
| `view_once` | Con `true` una foto o un video si vedono una volta sola. Solo WhatsApp |
| `reply_to` | Id del messaggio a cui rispondere |
| `mentions` | Nei gruppi, un elenco di nomi o di id presi da `/v1/people`. I nomi che mancano nel testo si aggiungono all'inizio. `"all"` tagga tutti su WhatsApp, se il gruppo lo permette |

Un messaggio porta una cosa sola tra `file`, `voice`, `sticker` e `contact`.

Se un nome non corrisponde a nessuno, o a più persone, non parte niente e arriva un errore.

Telegram dà a un messaggio l'id definitivo solo dopo l'invio. In quel caso l'evento contiene sia `message.id` sia `previous_id`; per un giorno si può ancora usare il primo.

## Un vocale con una voce generata

Piuma non genera voci: riceve l'audio da chi lo sa fare. Con ElevenLabs, per esempio:

```sh
curl "https://api.elevenlabs.io/v1/text-to-speech/$VOICE_ID" \
  -H "xi-api-key: $ELEVENLABS_API_KEY" -H "Content-Type: application/json" \
  -d '{"text": "Ciao, arrivo alle otto"}' -o /tmp/voce.mp3

curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/messages \
  -d '{"account": "wa-1", "chat": "393331234567@s.whatsapp.net", "voice": "/tmp/voce.mp3"}'
```

Va bene qualsiasi altro servizio, anche uno che funziona su questo computer: a Piuma serve solo il file.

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
| `POST /v1/delete-for-me` | Elimina il messaggio `id` solo per te |
| `POST /v1/forward` | Inoltra il messaggio `id` alle chat in `to`, un elenco di id dello stesso account |
| `POST /v1/polls` | Invia un sondaggio: `question`, `options` (da 2 a 12) e `multiple`. Solo WhatsApp |
| `POST /v1/votes` | Vota nel sondaggio `id` le risposte in `options`; vuoto, toglie il voto. Solo WhatsApp |
| `POST /v1/star` | Segna il messaggio `id` come importante; con `on: false` toglie il segno. Solo WhatsApp |
| `POST /v1/pin` | Fissa il messaggio `id` nella chat; con `"on": false` lo toglie |
| `POST /v1/retry` | Riprova a inviare il messaggio `id`, se non è partito |
| `POST /v1/download` | Scarica il file del messaggio `id` e dice dove si trova. Uno sticker con il suono ha anche `sound`, il percorso del suo audio |
| `POST /v1/typing` | Mostra che stai scrivendo; con `on: false` smette |
| `POST /v1/read` | Segna una chat come letta |
| `POST /v1/chats` | Trova una persona dal numero (`phone`) e prepara la chat. Solo WhatsApp |
| `POST /v1/chats/settings` | Cambia una chat: `pinned`, `archived`, `unread`, `blocked`, `muted` (`true`, `false` o quante ore) e, su WhatsApp, `disappearing` (secondi) |
| `POST /v1/chats/clear` | Svuota una chat |
| `POST /v1/chats/delete` | Elimina una chat |
| `POST /v1/contacts` | Salva un contatto: `first_name`, `last_name` e `phone`, o `chat` su Telegram |
| `POST /v1/statuses` | Pubblica uno stato WhatsApp: `text`, oppure `file` con `text` come didascalia |
| `POST /v1/groups` | Crea un gruppo con `name` e `people`, un elenco di numeri. Solo WhatsApp |
| `POST /v1/groups/settings` | Cambia `name`, `description`, `only_admins_write`, `only_admins_edit` |
| `POST /v1/groups/people` | Cambia le persone: elenchi `add`, `remove`, `promote` e `demote` |
| `POST /v1/groups/invite` | Il link d'invito; con `reset: true` ne crea uno nuovo e annulla il vecchio |
| `POST /v1/groups/join` | Entra in un gruppo dal `link`. Solo WhatsApp |
| `POST /v1/groups/leave` | Esce dal gruppo |

Leggere i messaggi da qui non li segna come letti. Reazioni, modifiche, eliminazioni per tutti e letture rispondono `{"accepted": true}` appena Piuma le prende in carico; se poi la rete le rifiuta, l'errore compare nella finestra di Piuma. Le altre aspettano la rete: rispondono `{"done": true}`, o la chat creata, solo quando è andata bene, altrimenti l'errore. I messaggi da vedere una volta non mostrano mai il contenuto.

Gli errori sono fatti così: `{"error": "chat non trovata"}`, con il codice HTTP adatto: 400 se la richiesta è sbagliata, 401 se la chiave non vale, 404 se qualcosa non esiste, 409 se non si può fare come chiesto, 503 se l'account non è collegato, 504 se la rete non risponde in tempo.

## Chiamate

WhatsApp e Tacitus. Una chiamata alla volta.

| Chiamata | |
| --- | --- |
| `GET /v1/calls` | La chiamata in corso. `state` vale `incoming`, `connecting`, `calling`, `ringing`, `talking` o `none` |
| `POST /v1/calls` | Chiama una chat, persona o gruppo. Facoltativi: `agent`, `video`, `link` (solo gruppi WhatsApp) |
| `POST /v1/calls/answer` | Risponde a quella in arrivo. Facoltativi: `agent`, `camera` |
| `POST /v1/calls/end` | Riaggancia, o rifiuta. Un agente finisce prima la frase, a meno di passare `now: true` |
| `POST /v1/calls/mute` | Spegne il microfono, o la voce dell'agente; con `on: false` si torna a sentire |
| `POST /v1/calls/agent` | Passa la parola a un agente a chiamata iniziata; con `on: false` torna alla persona |
| `POST /v1/calls/say` | Fa sentire il file audio `file`. Risponde con i secondi ancora da dire. `stop: true` butta ciò che restava |
| `GET /v1/calls/listen` | Aspetta una frase e la restituisce scritta in `text`, fino a `wait` secondi (25 al massimo). Serve la trascrizione attiva in Piuma |
| `GET /v1/calls/audio` | La voce dell'altra persona, in diretta, finché dura la chiamata |
| `POST /v1/calls/audio` | La voce dell'agente, in diretta o a pezzi |

Con `agent: true` non si usano microfono e altoparlante: parla il tuo programma. L'audio è PCM a 16 bit, little endian, mono, 16000 Hz, senza intestazione. Nella finestra della chiamata resta il pulsante per riprendere la parola.

Per una risposta semplice bastano `say` e `listen`:

```sh
curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/calls \
  -d '{"account": "wa-1", "chat": "393331234567@s.whatsapp.net", "agent": true}'
curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/calls/say -d '{"file": "/tmp/voce.mp3"}'
curl -H "Authorization: Bearer $KEY" "http://127.0.0.1:48426/v1/calls/listen?wait=20"
curl -H "Authorization: Bearer $KEY" http://127.0.0.1:48426/v1/calls/end -d '{}'
```

Per una conversazione vera, in cui ci si può interrompere, conviene la voce in diretta. [Questo programma](https://github.com/FlamelP/piuma/blob/main/docs/examples/elevenlabs_call.py) collega una chiamata di Piuma a un agente di ElevenLabs; con un altro servizio cambia solo la parte che gli parla.

Chi risponde deve sapere subito che parla con un'AI, e in molti paesi è obbligatorio. Non imitare la voce di una persona vera senza il suo permesso.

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
| `call.incoming`, `call.answered`, `call.ended` | Una chiamata arriva, comincia o finisce. `video` dice se è una videochiamata |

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
