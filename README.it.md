<p align="center"><img src="docs/icon.png" width="112" alt="Icona di Piuma"></p>

# Piuma

Un'app leggera per macOS, Windows e Linux che tiene più account WhatsApp, Telegram e Tacitus in una sola finestra. È scritta in Rust e non contiene un browser.

[Read in English](README.md)

![Piuma con una conversazione inventata](docs/chat.png)

> **Piuma non è ufficiale.** Usa le API di Telegram e fa parte del suo ecosistema, ma non è fatta né approvata da Telegram, WhatsApp o Meta. Un'app non ufficiale può violare le condizioni di WhatsApp e far sospendere l'account. Leggi [Rischi](#rischi) prima di collegare un account che non puoi permetterti di perdere.

## Cosa fa

- Più account WhatsApp, Telegram e [Tacitus](https://github.com/ethos-adamas/tacitus) insieme, ognuno con il suo colore: sai sempre da quale scrivi
- Accesso a entrambi con il codice QR
- Si ricollega da sola dopo una sospensione o una caduta di rete, e recupera i messaggi persi
- I messaggi scritti senza rete aspettano e partono da soli quando torna. Dopo un giorno, o se vengono rifiutati, decidi tu se riprovare
- Emoji per nome: scrivi `:triste` o `:pizza` e scegli dall'elenco
- Reazioni, con chi le ha messe e un avviso quando qualcuno reagisce a un tuo messaggio
- Grassetto, corsivo, sbarrato, codice, elenchi e citazioni: da tastiera, dal pulsante `Aa` o selezionando il testo che stai scrivendo. Valgono su WhatsApp e Telegram
- Testo dei messaggi selezionabile, anche solo una parte
- Le chat con una bozza stanno in cima all'elenco, sotto quelle fissate
- Contatti da salvare con nome e cognome: arrivano anche al telefono e agli altri dispositivi. Per scrivere a un numero WhatsApp non serve salvarlo
- Risposte, modifiche, menzioni, sondaggi, sticker con o senza suono, GIF, vocali, foto e video
- Ricerca in tutto Telegram, e anteprima dei link di ogni sito
- Dettagli dei gruppi: persone, permessi, media, community, chi ha letto (WhatsApp)
- Ora di lettura dei tuoi messaggi e ultimo accesso, quando l’altra persona non li nasconde. WhatsApp dice l’ultimo accesso solo se anche tu ti mostri in linea mentre usi Piuma: si accende nelle impostazioni
- Chiamate WhatsApp con cancellazione dell’eco e videochiamate sperimentali
- Chiamate e videochiamate Tacitus, a due e di gruppo, cifrate da un capo all’altro, con la condivisione dello schermo e un volume per ogni persona. Per mostrare il tuo schermo serve macOS 14 sul Mac, e PipeWire su Linux
- Il resto di Tacitus: messaggi fissati, foto del profilo e nome utente, note per te, e un link o un codice QR per farti aggiungere. Le chat fissate o archiviate e i gruppi silenziati sono gli stessi su tutti i tuoi dispositivi
- Le prime foto e i primi video di un contatto Tacitus aspettano il tuo sì, e puoi bloccare i file di una persona o di tutti
- Chi è in linea ha un pallino verde nell’elenco delle chat e tra le persone di un gruppo. Su WhatsApp si vede solo nella chat aperta, e solo se ti mostri in linea anche tu
- Microfono, altoparlanti e fotocamera a scelta, anche durante una chiamata. Senza microfono puoi comunque ascoltare. Il permesso si chiede prima della prima chiamata: sul Mac lo chiede il sistema, su Windows e Linux lo chiede Piuma. Se il sistema blocca l’accesso, Piuma dice dove sbloccarlo
- Lettore interno per video H.264 in file MP4, MOV e M4V su Windows e Linux
- Foto dei messaggi e del profilo da ingrandire con un clic
- Un filtro per vedere solo le chat da leggere
- Quante chat vuoi fissate in alto, solo in Piuma
- Aggiornamenti dall'app, con un clic
- Uno sfondo per tutte le chat, o uno diverso per ognuna
- Trascrizione dei vocali e dettatura, fatte sul tuo computer con [Whisper](https://github.com/ggml-org/whisper.cpp)
- Server MCP facoltativo: un'AI può leggere le chat WhatsApp e preparare bozze. Con altri tre permessi può inviare e organizzare le chat, inviare file e vocali, e telefonare parlando al posto tuo. Sono tutti spenti finché non li accendi, e non può mai eliminare, bloccare o uscire dai gruppi. Nelle Impostazioni ci sono i passaggi per Claude, Claude Code, ChatGPT, Codex, Gemini CLI, Cursor, VS Code e LM Studio; vale anche per gli altri programmi che usano server MCP locali
- [API locale](docs/api.it.md) per i tuoi programmi: fare tutto ciò che fai tu in chat, farsi avvisare a ogni messaggio e parlare nelle chiamate WhatsApp e Tacitus, per esempio con una voce di ElevenLabs. La documentazione si legge anche in Piuma, o si scarica. Spenta finché non la accendi
- Interfaccia in italiano e inglese, chiara e scura

Con account veri collegati usa all'incirca da 110 a 310 MB di memoria su macOS, misurati su un solo Mac Apple silicon. Su Windows e Linux non è stata misurata.

## Installazione

| Sistema | File |
| --- | --- |
| macOS, Apple silicon e Intel | [Piuma-mac.dmg](https://github.com/FlamelP/piuma/releases/latest/download/Piuma-mac.dmg) |
| Windows 10 e 11, 64 bit | [Piuma-windows-x64.zip](https://github.com/FlamelP/piuma/releases/latest/download/Piuma-windows-x64.zip) |
| Debian, Ubuntu e derivate, 64 bit | [Piuma-linux-x64.deb](https://github.com/FlamelP/piuma/releases/latest/download/Piuma-linux-x64.deb) |
| Altre versioni di Linux, 64 bit | [Piuma-linux-x64.tar.gz](https://github.com/FlamelP/piuma/releases/latest/download/Piuma-linux-x64.tar.gz) |

**La versione usata ogni giorno è quella per macOS.** Quelle per Windows e Linux sono nuove: vengono compilate e provate in automatico, ma nessuno le ha ancora usate con account veri. La versione per Mac Intel non è stata provata su un Mac Intel.

I file non sono firmati con un certificato da sviluppatore a pagamento, quindi la prima volta il sistema ti avvisa:

- **macOS:** trascina Piuma in Applicazioni e aprila. Quando macOS la blocca, vai in Impostazioni di Sistema, Privacy e sicurezza, e premi Apri comunque.
- **Windows:** estrai tutta la cartella e apri `Piuma.exe`. Se compare SmartScreen, premi Ulteriori informazioni, poi Esegui comunque.
- **Linux:** installa il pacchetto con `sudo apt install ./Piuma-linux-x64.deb`, oppure estrai l'archivio e avvia `./piuma`.

Se non ti fidi di un file scaricato, confrontalo con `SHA256SUMS.txt` nella [pagina della versione](https://github.com/FlamelP/piuma/releases/latest) o compila Piuma da te.

Dalla 0.4.2 Piuma si aggiorna da sola: due volte al giorno chiede a GitHub se c'è una versione nuova, e la installa quando premi Aggiorna. Prima controlla ogni file con `SHA256SUMS.txt`. Su Debian e Ubuntu il sistema chiede la tua password. Il controllo si spegne dalle impostazioni.

### Aggiunte facoltative

- **Trascrizione:** premi "Attiva la trascrizione" nelle impostazioni, oppure "Trascrivi" su un vocale. Piuma scarica il modello una volta sola (574 MB). [whisper.cpp](https://github.com/ggml-org/whisper.cpp) è già nei file da scaricare. Su Windows, Linux e Mac Intel serve un processore con AVX2: quasi tutti dal 2015 in poi.
- **Su Windows e Linux**, Piuma riproduce direttamente le GIF di WhatsApp. Aggiungi FFmpeg al PATH per ascoltare musica in formati diversi da M4A, inviare file GIF o salvare i vocali in M4A. Esegui `ffmpeg -version` nel terminale per verificare l’installazione. [Scarica FFmpeg](https://ffmpeg.org/download.html)

Su Windows e Linux, chiudere la finestra chiude Piuma. Riducila a icona per continuare a ricevere.

### Compilarla da te

Serve una versione recente di [Rust](https://rustup.rs). Su macOS `./crea-app.sh` compila Piuma e la mette in `/Applications`; se c'è `cmake`, compila anche Whisper. Altrove Whisper si compila con `pacchetti/whisper.sh`, e `whisper-cli` va accanto a Piuma o nel PATH. Su Windows e Linux:

```sh
git clone https://github.com/FlamelP/piuma.git
cd piuma
cargo build --release
```

Installa NASM per rendere più veloce H.264. Su Debian e Ubuntu installa anche `libasound2-dev`, `libwayland-dev` e `libclang-dev`. Per le emoji a colori metti `NotoColorEmoji.ttf` accanto al programma o installa `fonts-noto-color-emoji`.

Per provarla con chat inventate, senza account, aggiungi `--demo`:

```sh
cargo run --release -- --demo
```

## Collegare gli account

**WhatsApp:** premi +, scegli WhatsApp e inquadra il codice dal telefono, in Impostazioni, Dispositivi collegati.

**Telegram:** Telegram chiede a ogni app una chiave propria, quindi Piuma non ne include una.

1. Accedi a [my.telegram.org](https://my.telegram.org) e apri "API development tools".
2. Crea un'app con un nome qualsiasi.
3. In Piuma premi +, scegli Telegram e incolla `api_id` e `api_hash`. Si fa una volta sola.
4. Inquadra il codice QR dal telefono, in Impostazioni, Dispositivi.

Non condividere la chiave: è legata al tuo account Telegram.

**Tacitus:** premi +, scegli Tacitus, conferma l'indirizzo del server e scegli un nome utente. Il tuo ID Tacitus è poi nelle impostazioni dell'account: dallo a chi vuole scriverti, oppure incolla quello di un'altra persona in una nuova chat. Se usi già Tacitus in un browser, scegli invece «Usi già Tacitus? Collega la tua identità»: Piuma mostra un codice da approvare lì, in Dispositivi, poi copia contatti, gruppi e messaggi e resta allineata con il browser. Le foto e i file vecchi si aprono quando è aperto anche il browser. Un'identità creata in Piuma esiste solo su questo computer, nell'archivio di Piuma: se togli l'account o perdi il computer non si recupera. Il primo messaggio da Piuma a ogni contatto parte quando siete in linea insieme: è lì che Tacitus apre la cifratura con un dispositivo nuovo. In un gruppo basta una persona in linea, e Piuma rimanda il messaggio agli altri quando si collegano.

## I tuoi dati

Piuma parla direttamente con WhatsApp, Telegram e il server Tacitus che scegli. Non ci sono server di Piuma, registrazioni o statistiche. Chat, chiavi di accesso e file scaricati restano sul tuo computer, in una cartella riservata al tuo utente:

- macOS: `~/Library/Application Support/Piuma`
- Windows: `%APPDATA%\Piuma`
- Linux: `~/.local/share/Piuma`

Piuma non li cifra: attiva la cifratura del disco (FileVault, BitLocker o LUKS).

Altri siti vengono contattati solo per queste funzioni:

| Funzione | Sito |
| --- | --- |
| Anteprima dei link che scrivi | il sito del link |
| Anteprima dei link che ricevi | il sito del link, se dalle impostazioni non la limiti a YouTube e Vimeo. I link che sembrano personali, come conferme e inviti, non vengono mai aperti |
| Chiamate Tacitus | il dispositivo di chi parla con te, che vede il tuo indirizzo di rete, oppure il ponte del tuo server Tacitus |
| Ricerca di GIF | GIPHY, con la tua chiave |
| Modello di Whisper | Hugging Face |
| Ricerca e scaricamento degli aggiornamenti | GitHub |

## Rischi

- **WhatsApp** non offre un'API pubblica per gli account personali. Piuma usa [whatsapp-rust](https://crates.io/crates/whatsapp-rust), i cui autori avvertono che l'account può essere sospeso.
- **Telegram** ammette le app di terzi che rispettano le sue [regole](https://core.telegram.org/api/terms) e tiene sotto osservazione gli account che le usano. Spam e invii di massa possono portare al blocco definitivo.
- Piuma mostra gli annunci ufficiali di Telegram nei canali e nei bot, tra i risultati della ricerca globale e sopra i video dei canali, perché lo chiedono le regole. Gli annunci li sceglie Telegram e i soldi vanno a Telegram: Piuma non guadagna nulla.
- Su Telegram Piuma comunica sempre letture, scrittura e presenza, non conserva foto e video che si autodistruggono e non dà le chat alle AI, perché lo chiedono le regole.
- **La ricerca in tutto Telegram** parte solo se la chiedi: fino a quel momento, quello che scrivi nel campo di ricerca resta sul tuo computer.

## Cosa manca

- Chiamate su Telegram
- Condividere il proprio schermo nelle chiamate WhatsApp, e spostare una chiamata Tacitus da un tuo dispositivo a un altro
- Chiamate Tacitus sulle reti che bloccano il traffico UDP
- Aggiungere altri dispositivi a un'identità Tacitus creata in Piuma
- Chiamate di gruppo WhatsApp sugli account per cui WhatsApp non le ha attivate dai computer
- Emoji personalizzate di Telegram Premium nelle reazioni: al loro posto compare ✨
- Versioni firmate e autenticate
- Su Windows e Linux: risposta dagli avvisi

## Sviluppo

```sh
cargo test
```

Per pubblicare una versione cambia `version` in `Cargo.toml` e le note in `pacchetti/note.md`, poi avvia il workflow `eseguibili` su `main` con `pubblica` selezionato. Prepara una bozza: le copie installate la vedono solo quando la pubblichi.

Commenti e nomi dei test sono in italiano. Ogni testo dell'interfaccia sta accanto alla sua traduzione nelle macro `t!` e `tf!`, definite in `src/lang.rs`.

## Licenza

[MIT](LICENSE). WhatsApp e Telegram sono marchi dei rispettivi proprietari.

Tacitus funziona grazie alla libreria del protocollo [Tacitus](https://github.com/ethos-adamas/tacitus), inclusa con il permesso di chi l'ha creata. Resta di sua proprietà e non è coperta dalla licenza MIT.
