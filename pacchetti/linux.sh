#!/bin/sh
# Prepara i pacchetti per Linux in target/pacchetti: un .deb e un .tar.gz che funziona da qualunque cartella.
set -e
cd "$(dirname "$0")/.."
VERSIONE=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
FUORI=target/pacchetti
NOTO=/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf
WHISPER=target/whisper/qui
pacchetti/whisper.sh
rm -rf $FUORI
mkdir -p $FUORI

DEB=$FUORI/deb
install -Dm755 target/release/piuma $DEB/usr/bin/piuma
# Non in /usr/bin: lì potrebbe esserci il whisper-cli di un altro pacchetto.
install -Dm755 $WHISPER/whisper-cli $DEB/usr/lib/piuma/whisper-cli
install -Dm644 $WHISPER/LICENSE.whisper.cpp $DEB/usr/share/doc/piuma/copyright.whisper.cpp
install -Dm644 pacchetti/piuma.desktop $DEB/usr/share/applications/piuma.desktop
install -Dm644 docs/icon.png $DEB/usr/share/icons/hicolor/256x256/apps/piuma.png
install -Dm644 $NOTO $DEB/usr/share/piuma/NotoColorEmoji.ttf
install -Dm644 LICENSE $DEB/usr/share/doc/piuma/copyright
install -Dm644 /usr/share/doc/fonts-noto-color-emoji/copyright $DEB/usr/share/doc/piuma/copyright.NotoColorEmoji
mkdir -p $DEB/DEBIAN
cat > $DEB/DEBIAN/control <<P
Package: piuma
Version: $VERSIONE
Architecture: amd64
Maintainer: FlamelP <106809497+FlamelP@users.noreply.github.com>
Section: net
Priority: optional
Depends: libc6, libasound2 | libasound2t64, libgl1, libxkbcommon0, libxkbcommon-x11-0, xdg-utils
Recommends: ffmpeg, xdg-desktop-portal
Homepage: https://github.com/FlamelP/piuma
Description: WhatsApp and Telegram accounts in one window
 Unofficial, lightweight desktop client. Not affiliated with WhatsApp,
 Meta or Telegram.
P
dpkg-deb --build --root-owner-group $DEB $FUORI/Piuma-linux-x64.deb

TAR=$FUORI/Piuma
install -Dm755 target/release/piuma $TAR/piuma
install -m755 $WHISPER/whisper-cli $TAR/whisper-cli
cp $WHISPER/LICENSE.whisper.cpp $TAR/
cp $NOTO LICENSE README.md README.it.md pacchetti/piuma.desktop $TAR/
cp docs/icon.png $TAR/piuma.png
cp /usr/share/doc/fonts-noto-color-emoji/copyright $TAR/LICENSE.NotoColorEmoji
tar -C $FUORI -czf $FUORI/Piuma-linux-x64.tar.gz Piuma
