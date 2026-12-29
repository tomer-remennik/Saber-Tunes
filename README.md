# SaberTunes

A small native music player for Beat Saber custom songs, for Windows and Linux.
It does what BeatSaberPlus' Menu Music does in the menu, without the game running.

It only reads the game folder. Settings and the song index live in
`%LOCALAPPDATA%\SaberTunes` on Windows and `~/.local/share/SaberTunes` on Linux.

## Setup

Download the latest version from the
[releases page](https://github.com/tomer-remennik/Saber-Tunes/releases/latest).

**Windows:** run `SaberTunes.exe`. There is nothing to install. To uninstall,
delete it and the settings folder above.

**Linux (x86_64):** unpack `SaberTunes-linux-x86_64.tar.gz` and add it to your
app menu:

```
tar xzf SaberTunes-linux-x86_64.tar.gz
./SaberTunes/install.sh
```

This installs for your user only, without root. You can also just run
`./SaberTunes/SaberTunes`. To uninstall, run `./SaberTunes/install.sh --remove`
and delete the settings folder above.

SaberTunes looks for Beat Saber in the usual BSManager and Steam folders,
including Flatpak Steam. If it picks the wrong one, or finds none, open Settings
(top right) and enter the folder that has `Beat Saber.exe` in it, for example
`C:\Users\you\BSManager\BSInstances\1.40.8` or
`/home/you/.local/share/Steam/steamapps/common/Beat Saber`.

## Playlists

The sidebar lists the playlists in the game's `Playlists` folder (`.bplist` and
`.json`, folders included; zipped `.blist` files are not read). Choosing one
shows and plays only its songs that you have downloaded. Songs are matched by
map hash, as the game's playlist mods do. The rescan button picks up new songs
and changed playlists; so does starting the app.

## Keys

| Key | Does |
| --- | --- |
| Media keys (anywhere) | play/pause, next, previous, stop |
| Space | play/pause |
| Left / Right | back / forward 5 seconds |
| Ctrl+Left / Ctrl+Right | previous / next song |
| Up / Down, M | volume, mute |
| S, L | shuffle, loop (all, one song, off) |
| Ctrl+F, Esc | search, clear search |

"Previous" restarts the song first if it is more than 3 seconds in.

## Build it yourself

Install Rust 1.95 or newer from https://rustup.rs, then run
`cargo build --release`. The program ends up in `target/release`. On Linux you
also need the ALSA headers and pkg-config first (`sudo apt install
libasound2-dev pkg-config` on Debian and Ubuntu).

Two tests need real maps and are skipped without them. Point
`SABERTUNES_TEST_DIR` (decoding and seeking) or `SABERTUNES_HASH_DIR` (playlist
hashes) at a `CustomLevels` folder to run them.

## Where things are

- `src/library.rs` finds maps and reads `Info.dat` (v2 and v4)
- `src/playlists.rs` reads playlists
- `src/queue.rs` decides what plays next (order, shuffle, loop)
- `src/player.rs` is the playback thread
- `src/audio.rs` decodes, resamples and outputs sound
- `src/media.rs` is keyboard media keys and the system's media controls
- `src/ui.rs`, `src/icons.rs`, `src/covers.rs` are the window
- `linux/` is the Linux installer and app menu entry

## Credits

Inspired by the Menu Music module of
[BeatSaberPlus](https://github.com/hardcpp/BeatSaberPlus). Playlist and hash
handling follow [BeatSaberPlaylistsLib](https://github.com/Zingabopp/BeatSaberPlaylistsLib)
and [SongCore](https://github.com/Kylemc1413/SongCore). No code is copied from them.

The bundled [Inter](https://rsms.me/inter) font is under the SIL Open Font
License 1.1, see `assets/Inter-LICENSE.txt`. Not affiliated with Beat Games.

This project was completely vibecoded, I published it as I know others wanted something like this too :)
