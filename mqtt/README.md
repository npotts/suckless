# The Book of mqttsuckless

<p align="center"><img src="assets/icon-256.png" width="128" alt="mqttsuckless icon: a broker hub fanning out to three clients"></p>

*Being a true and faithful account of the MQTT client that was made in the
image of its users, compiled and not interpreted, and in which there is no
JavaScript at all, nor shall there ever be.*

---

## Genesis

> **1** In the beginning God created the heaven and the earth.
> **2** And the earth was without form, and void; and darkness was upon the
> face of the deep. …
> **3** And God said, Let there be light: and there was light.
> **4** And God saw the light, that it was good: and God divided the light
> from the darkness.
> **5** And God called the light Day, and the darkness he called Night. And
> the evening and the morning were the first day. …



Some time much later, in a hot August afternoon, some Adamite decided to finish off a mqtt application that errored, was slow, laden with JavaScript, and segfaulted often.

With much consternation, a new app was born.

## The Commandments

These are the laws handed down unto this client, which it keepeth:

1. **Thou shalt not show an alert box.** No modal shall rise up and smite the
   user. Errors are written instead in the Log, which may be hidden with F12
   and scrolled at leisure.
2. **Thou shalt not be made of JavaScript.** It is compiled to one native
   binary, for Linux, Windows and macOS.
3. **Thou shalt be fast.** Upwards of a hundred thousand messages a second are
   received and kept, and only the rows that are seen are drawn.
4. **Thou shalt speak MQTT 3.1.1 and MQTT 5,** over TCP, TLS, WebSockets and
   secure WebSockets. (3.1 was cast out, and none mourned it.)
5. **Thou shalt not resize a pane the user did not resize.** Long names are
   shortened instead, and a pane changes size only when the user drags it.

## The Views

- **Observe**: the subscriptions on the left, which thou mayest tick and untick;
  every message that cometh in, in a table; and below it the chosen message,
  laid bare as **Text, ANSI, Hex, Base64, JSON, XML, Image** or **Props**
  (the MQTT 5 properties), with *Auto* to discern which.
- **Monitor Topic**: one subscription, chosen or typed, and its newest message
  shown full, with all its metadata: time, size, QoS, retained, age, type.
- **Text Stream**: a long scroll of text messages, one after another, as the
  prophets wrote them, with their ANSI colours preserved. That which is not
  text is passed over, and numbered among the skipped.
- **Plot**: numbers drawn out of messages by a regex, or taken whole, and
  plotted against time, one line per topic, over 1m, 5m, 10m, 1h, 6h, 24h,
  or forever (which, in this case, means "from the first data point to the
  last").


## Shortcuts

| Key | Deed |
|---|---|
| **Esc** | Clears the current tab and the log (or closes Settings) |
| **F12** | Shows or hides the Log / Send pane |
| **F1** | Pause / resume |
| Ctrl+K | Connect / disconnect |
| Ctrl+, | Settings |
| Ctrl+1 – 4 | Observe, Monitor Topic, Text Stream, Plot |
| Ctrl+Q | Quit (go in peace) |

These may be rebound in **Settings → Keys**.

## Configuration

Configuration is per XDG standards.
A local copy will be created on first run.
Passwords are stored in cleartext.


```
~/.config/mqttsuckless/config.yaml      (Linux)
~/Library/Application Support/mqttsuckless/config.yaml   (macOS)
%APPDATA%\mqttsuckless\config.yaml      (Windows)
```

## Building and Testing

* Rust 1.95 or newer is required.

### Testing
```sh
cargo test                          # the quick tests
cargo test -- --include-ignored     # also the UI and broker tests
```

```sh
cargo build --release
./target/release/mqttsuckless              # opens the default (or last) connection
./target/release/mqttsuckless broker:1883  # or a host, or a saved connection's name
```


* The UI tests draw the app off-screen, and set their screenshots in `target/ui-snapshots/`
* The broker tests require a local mosquitto, with anonymous TCP on port 18831 and WebSockets on 18832.

### Installing icons

Install the icon and the menu entry:

```sh
for s in 16 24 32 48 64 128 256 512; do
  install -Dm644 assets/icon-$s.png ~/.local/share/icons/hicolor/${s}x${s}/apps/mqttsuckless.png
done
install -Dm644 assets/icon.svg ~/.local/share/icons/hicolor/scalable/apps/mqttsuckless.svg
install -Dm644 assets/mqttsuckless.desktop ~/.local/share/applications/mqttsuckless.desktop
```
