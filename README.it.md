<p align="center"><img src="docs/icon.png" width="112" alt="Icona di Piuma"></p>

# Piuma

Un'app leggera per macOS che tiene più account WhatsApp e Telegram in una sola finestra. È scritta in Rust e non contiene un browser.

[Read in English](README.md)

![Piuma con una conversazione inventata](docs/chat.png)

> **Piuma non è ufficiale.** Usa le API di Telegram e fa parte del suo ecosistema, ma non è fatta né approvata da Telegram, WhatsApp o Meta. Un'app non ufficiale può violare le condizioni di WhatsApp e far sospendere l'account. Leggi [Rischi](#rischi) prima di collegare un account che non puoi permetterti di perdere.

## Cosa fa

- Più account WhatsApp e Telegram insieme, ognuno con il suo colore: sai sempre da quale scrivi
- Accesso a entrambi con il codice QR
- Risposte, reazioni, modifiche, menzioni, sondaggi, sticker, GIF, vocali, foto e video
- Dettagli dei gruppi: persone, permessi, media, community, chi ha letto (WhatsApp)
- Chiamate e videochiamate WhatsApp (sperimentali)
- Uno sfondo per tutte le chat, o uno diverso per ognuna
- Trascrizione dei vocali e dettatura, fatte sul Mac con [Whisper](https://github.com/ggml-org/whisper.cpp)
- Server MCP facoltativo: un'AI può leggere le chat WhatsApp e preparare bozze. È spento finché non lo accendi e non può inviare nulla
- Interfaccia in italiano e inglese, chiara e scura

Con account veri collegati usa all'incirca da 110 a 270 MB di memoria, misurati su un solo Mac Apple silicon.

## Installazione

Non c'è ancora una versione pronta da scaricare: va compilata. Servono un Mac Apple silicon, una versione recente di [Rust](https://rustup.rs) e gli strumenti da riga di comando di Xcode. È stata provata solo su macOS 26.

```sh
git clone https://github.com/FlamelP/piuma.git
cd piuma
./crea-app.sh
```

Lo script compila Piuma e la mette in `/Applications`. La firma vale solo per il tuo Mac, quindi dopo un aggiornamento macOS può richiedere i permessi per microfono, fotocamera e notifiche.

Per provarla con chat inventate, senza account:

```sh
cargo run --release -- --demo
```

Per la trascrizione esegui anche `brew install whisper-cpp`, poi scarica il modello dalle impostazioni di Piuma (574 MB).

## Collegare gli account

**WhatsApp:** premi +, scegli WhatsApp e inquadra il codice dal telefono, in Impostazioni, Dispositivi collegati.

**Telegram:** Telegram chiede a ogni app una chiave propria, quindi Piuma non ne include una.

1. Accedi a [my.telegram.org](https://my.telegram.org) e apri "API development tools".
2. Crea un'app con un nome qualsiasi.
3. In Piuma premi +, scegli Telegram e incolla `api_id` e `api_hash`. Si fa una volta sola.
4. Inquadra il codice QR dal telefono, in Impostazioni, Dispositivi.

Non condividere la chiave: è legata al tuo account Telegram.

## I tuoi dati

Piuma parla direttamente con WhatsApp e Telegram. Non ci sono server di Piuma, registrazioni o statistiche. Chat, chiavi di accesso e file scaricati restano in `~/Library/Application Support/Piuma`, in una cartella leggibile solo dal tuo utente. Piuma non li cifra: usa FileVault.

Altri siti vengono contattati solo per queste funzioni:

| Funzione | Sito |
| --- | --- |
| Anteprima dei link che scrivi | il sito del link |
| Anteprima dei link che ricevi | solo YouTube e Vimeo |
| Ricerca di GIF | GIPHY, con la tua chiave |
| Modello di Whisper | Hugging Face |

## Rischi

- **WhatsApp** non offre un'API pubblica per gli account personali. Piuma usa [whatsapp-rust](https://crates.io/crates/whatsapp-rust), i cui autori avvertono che l'account può essere sospeso.
- **Telegram** ammette le app di terzi che rispettano le sue [regole](https://core.telegram.org/api/terms) e tiene sotto osservazione gli account che le usano. Spam e invii di massa possono portare al blocco definitivo.
- Su Telegram Piuma comunica sempre letture, scrittura e presenza, non conserva foto e video che si autodistruggono e non dà le chat alle AI, perché lo chiedono le regole.
- **Mancanza nota:** le regole di Telegram chiedono alle app che mostrano i canali di supportare i messaggi sponsorizzati. Piuma ancora non lo fa.

## Cosa manca

- Chiamate Telegram
- Chiamate di gruppo WhatsApp sugli account per cui WhatsApp non le ha attivate dai computer
- Versioni autenticate da Apple, Mac Intel, altri sistemi

## Sviluppo

```sh
cargo test
```

Commenti e nomi dei test sono in italiano. Ogni testo dell'interfaccia sta accanto alla sua traduzione nelle macro `t!` e `tf!`, definite in `src/lang.rs`.

## Licenza

[MIT](LICENSE). WhatsApp e Telegram sono marchi dei rispettivi proprietari.
