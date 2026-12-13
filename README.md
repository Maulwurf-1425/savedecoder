# Savedecoder

Ein universeller Spielstand-Editor für Steam-Spiele unter Windows. Er erkennt Spielstände
**am Format statt am Spiel**. Es gibt also keinen spielspezifischen Code: Neue Spiele
funktionieren automatisch, wenn ihr Spielstand ein unterstütztes Format nutzt.

## Download

**[Neueste Version herunterladen](https://github.com/Maulwurf-1425/savedecoder/releases/latest/download/Savedecoder.exe)**:
eine einzelne `.exe`, keine Installation nötig. Die App zeigt selbst an, wenn eine neuere Version verfügbar ist.

Alle Versionen findest du unter [Releases](https://github.com/Maulwurf-1425/savedecoder/releases).
Die Programme sind nicht signiert. Windows SmartScreen kann deshalb beim ersten Start warnen
(„Weitere Informationen“ → „Trotzdem ausführen“).

## Was es kann

- **Steam-Bibliothek scannen:** installierte Spiele, Engine und Speicherorte finden
- **Spielstände anzeigen und bearbeiten**, als Baum mit Suche
- **Vergleichen:** zwei Spielstände gegenüberstellen und einen Wert über seine Änderung finden
  („vorher 500 Gold, jetzt 650“)
- **Sicher speichern:** Jede Änderung wird vor dem Schreiben geprüft, und vorher wird immer
  ein Backup angelegt (wiederherstellbar in der App)

### Unterstützte Formate

| Format | Typische Spiele |
|---|---|
| JSON, INI, Schlüssel-Wert-Text, Godot-Textformat | viele Unity-, Godot- und Indie-Spiele |
| Unreal Engine (GVAS, Property-Tags UE4–UE5) | Unreal-Spiele |
| Unity PlayerPrefs (Registry) | viele Unity-Spiele |
| XML | Unity/.NET (`XmlSerializer`) |
| .NET BinaryFormatter | ältere Unity-Spiele |
| SQLite | Spiele mit Datenbank-Spielstand |
| Ruby Marshal | RPG Maker XP / VX / VX Ace |
| Python Pickle | Ren'Py |
| beliebige unverschlüsselte Binärdaten | über „freie Positionen“ (Wert an einer Byte-Stelle) |

Dazu gehören jeweils auch verpackte Varianten: gzip, zlib (auch blockweise), zstd, lz4, Zip,
Base64, Hex, UTF-16 und LZ-String, auch mehrfach verschachtelt.

### Bewusst nicht unterstützt

- **verschlüsselte Spielstände** (werden erkannt und nur angezeigt)
- **Spiele mit Anti-Cheat** (EasyAntiCheat, BattlEye): Bearbeiten ist gesperrt
- Spielstände, die nur auf einem Server liegen

## Hinweise

- Das Spiel beim Bearbeiten schließen. Ist Steam Cloud aktiv, kann Steam die Änderung sonst überschreiben.
- Backups liegen unter `%LOCALAPPDATA%\savedecoder\backups`.
- Nur für eigene Einzelspieler-Spielstände gedacht.

## Selbst bauen

Voraussetzungen: [Rust](https://rustup.rs) und die Visual Studio Build Tools (C++).

```
cargo test                                  # Tests
cargo build --release -p savedecoder-app    # App  → target/release/savedecoder-app.exe
cargo build --release -p savedecoder        # CLI  → target/release/savedecoder.exe
```

Aufbau:

- `crates/core`: die gesamte Logik (Erkennung, Parser, Zurückschreiben, Backups)
- `crates/cli`: Kommandozeile (`savedecoder --help`)
- `app/`: Tauri-Oberfläche (Frontend ohne Build-Schritt in `app/ui`)
