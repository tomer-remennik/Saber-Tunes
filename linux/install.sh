#!/bin/sh
# Installs SaberTunes for the current user. Run with --remove to undo it.
set -e
here=$(cd "$(dirname "$0")" && pwd)
data=${XDG_DATA_HOME:-$HOME/.local/share}
bin=$HOME/.local/bin
app=$data/applications/SaberTunes.desktop
icon=$data/icons/hicolor/256x256/apps/sabertunes.png

if [ "$1" = "--remove" ]; then
    rm -f "$bin/sabertunes" "$app" "$icon"
    echo "Removed. Your settings are still in $data/SaberTunes."
    exit
fi

mkdir -p "$bin" "$(dirname "$app")" "$(dirname "$icon")"
install -m 755 "$here/SaberTunes" "$bin/sabertunes"
install -m 644 "$here/sabertunes.png" "$icon"
sed "s|^Exec=.*|Exec=\"$bin/sabertunes\"|" "$here/SaberTunes.desktop" > "$app"
echo "Installed. SaberTunes is in your app menu, or run: $bin/sabertunes"
