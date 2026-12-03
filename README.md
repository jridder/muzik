# Muzik

A music player for GNOME: your music library and internet radio, with a live
graph of the sound as you hear it.

- **Library**: songs, albums and artists from your music folders, with cover art
  (embedded, or `cover.jpg`/`folder.jpg` next to the files). Albums without
  one get their cover from MusicBrainz and the Cover Art Archive (or the
  iTunes search); internet radio shows the cover and album of the song
  playing. This can be turned off in Preferences.
- **Playlists**: make them from the Songs table (select several, right-click),
  an album, the song playing or the whole queue; reorder by dragging or from
  a song's menu, remove with undo, rename, delete, export as M3U. Playlists
  can hold radio streams too.
- **Internet radio**: play any stream URL (`.pls` and `.m3u` playlists too),
  bookmark the ones you like, and see what's playing (station names and
  now-playing titles from ICY metadata)
- **Shuffle and repeat** (all or one song), from the bar, the keyboard
  (<kbd>Ctrl</kbd>+<kbd>U</kbd>, <kbd>Ctrl</kbd>+<kbd>R</kbd>) or GNOME's media
  controls; turning shuffle off puts the queue back in order
- **Gapless playback** from one track to the next, whatever their formats
- **The graph**: a spectrum (bass on the left) or a scrolling left/right level
  history — click it to switch
- **Media keys and GNOME's media controls** (MPRIS)
- Plays nearly any format, thanks to [libVLC](https://www.videolan.org/vlc/libvlc.html)

Written in Rust with GTK 4 and libadwaita.

## How it plays

libVLC (VLC 4, built from master) decodes; Muzik plays the audio to PipeWire
itself, as 48 kHz stereo float. Every buffer is lined up with the moment it
reaches the speakers, so the graph, the position and the now-playing title
follow what you actually hear, and tracks follow each other without a gap.
Clock drift is absorbed by playing up to 0.1 % faster or slower rather than by
skipping or inserting audio. See [`src/engine/output.rs`](src/engine/output.rs).

Muzik reads http(s) radio streams itself so it can ask for ICY metadata
(libVLC 4's http access doesn't) and follow playlists; other streams, and
servers it can't talk to, are left to libVLC.

## Building

Muzik builds inside the GNOME SDK, so the host needs only Flatpak:

```sh
flatpak install --user flathub org.gnome.Sdk//51 \
    org.freedesktop.Sdk.Extension.rust-stable//26.08 \
    org.freedesktop.Sdk.Extension.llvm23//26.08

# The Flatpak (builds libVLC from VLC master first; that takes a while):
scripts/make-flatpak.sh
```

For development, build libVLC once and run cargo in the SDK:

```sh
scripts/build-vlc.sh /path/to/vlc   # a VLC master checkout
scripts/sdk.sh cargo run
scripts/sdk.sh cargo test
```

`scripts/ui-test.sh` runs the app headless (GTK's Broadway backend) with a
`MUZIK_SCRIPT` to drive it and take screenshots; see `src/ui/script.rs`.

The libVLC bindings in `crates/vlc-sys` are generated from VLC's headers with
`scripts/gen-vlc-bindings.sh`.

## License

GPL-3.0-or-later. libVLC is LGPL-2.1-or-later.
