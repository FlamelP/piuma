#!/bin/sh
# Compila Piuma e la installa nelle Applicazioni. Con --solo-app la lascia in target/nuova, per distribuirla;
# con --solo-app --pronto usa il programma già compilato in target/release.
set -e
cd "$(dirname "$0")"
if [ "$2" = "--pronto" ]; then
  test -x target/release/piuma
elif [ "$1" = "--solo-app" ]; then
  # Una sola app per i Mac Apple silicon e Intel.
  cargo build --release --target aarch64-apple-darwin
  cargo build --release --target x86_64-apple-darwin
  mkdir -p target/release
  lipo -create -output target/release/piuma target/aarch64-apple-darwin/release/piuma target/x86_64-apple-darwin/release/piuma
  pacchetti/whisper.sh aarch64-apple-darwin
  pacchetti/whisper.sh x86_64-apple-darwin
  mkdir -p target/whisper/mac
  lipo -create -output target/whisper/mac/whisper-cli target/whisper/*-apple-darwin/whisper-cli
  cp target/whisper/aarch64-apple-darwin/LICENSE.whisper.cpp target/whisper/mac/
else
  cargo build --release
  # Serve cmake. Senza, resta valido il whisper-cli installato a parte.
  if command -v cmake > /dev/null; then pacchetti/whisper.sh; fi
fi
# Si prepara a parte e si scambia alla fine: se macOS legge l'app a metà, ne ricorda un'icona bianca.
NUOVA=target/nuova/Piuma.app
rm -rf target/nuova
mkdir -p $NUOVA/Contents/MacOS $NUOVA/Contents/Resources
cp icona/piuma.icns $NUOVA/Contents/Resources/piuma.icns
cp target/release/piuma $NUOVA/Contents/MacOS/piuma
# Il programma che trascrive i vocali: per tutti i Mac se l'app si distribuisce, altrimenti solo per questo.
if [ "$1" = "--solo-app" ]; then WHISPER=target/whisper/mac; else WHISPER=target/whisper/qui; fi
if [ "$1" = "--solo-app" ] || [ -x $WHISPER/whisper-cli ]; then
  cp $WHISPER/whisper-cli $NUOVA/Contents/MacOS/whisper-cli
  cp $WHISPER/LICENSE.whisper.cpp $NUOVA/Contents/Resources/
  codesign --force --sign - $NUOVA/Contents/MacOS/whisper-cli
fi
cat > $NUOVA/Contents/Info.plist <<'P'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleDevelopmentRegion</key><string>en</string>
<key>CFBundleName</key><string>Piuma</string>
<key>CFBundleIdentifier</key><string>app.piuma.desktop</string>
<key>CFBundleExecutable</key><string>piuma</string>
<key>CFBundleIconFile</key><string>piuma</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>VERSIONE</string>
<key>CFBundleVersion</key><string>VERSIONE</string>
<key>NSMicrophoneUsageDescription</key><string>Serve per i messaggi vocali, il dettato e le chiamate.</string>
<key>NSCameraUsageDescription</key><string>Serve per le videochiamate.</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
P
mkdir -p $NUOVA/Contents/Resources/{it,en}.lproj
cat > $NUOVA/Contents/Resources/it.lproj/InfoPlist.strings <<'P'
"NSMicrophoneUsageDescription" = "Serve per i messaggi vocali, il dettato e le chiamate.";
"NSCameraUsageDescription" = "Serve per le videochiamate.";
P
cat > $NUOVA/Contents/Resources/en.lproj/InfoPlist.strings <<'P'
"NSMicrophoneUsageDescription" = "Needed for voice messages, dictation and calls.";
"NSCameraUsageDescription" = "Needed for video calls.";
P
# Un numero nuovo a ogni creazione: il Mac tiene in memoria l'icona per versione, e una copia vuota resterebbe lì.
plutil -replace CFBundleShortVersionString -string "$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)" $NUOVA/Contents/Info.plist
plutil -replace CFBundleVersion -string "$(date +%Y%m%d.%H%M%S)" $NUOVA/Contents/Info.plist
codesign --force --sign - $NUOVA
if [ "$1" = "--solo-app" ]; then exit 0; fi
# Si prepara a parte e si scambia in un colpo: il Mac non vede mai un'app a metà.
DOVE=/Applications/Piuma.app
rm -rf target/vecchia
if [ -d $DOVE ]; then mv $DOVE target/vecchia; fi
mv $NUOVA $DOVE
# Se resta, il Mac può aprire quella vecchia al posto della nuova.
rm -rf target/vecchia
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f $DOVE
