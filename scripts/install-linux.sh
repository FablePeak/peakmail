#!/bin/sh
# Builds PeakMail and installs it for this user, on Linux.
#
# For using the app rather than working on it: after this, PeakMail is in the
# app grid or menu with its icon, can be chosen to open email links (Settings,
# Accounts, Email links), and survives `cargo clean`.
#
#   scripts/install-linux.sh              build, then install
#   scripts/install-linux.sh --no-build   install what is already in target/release
#   scripts/install-linux.sh --uninstall  take it away again
#
# Everything goes under your home directory and nothing needs root. Your mail
# is not touched: the store lives in ~/.local/share/peakmail and the accounts in
# ~/.config/peakmail, and this writes to neither.
#
# Gmail's one-button sign-in needs the Google OAuth client set while building,
# in PEAKMAIL_GOOGLE_CLIENT_ID and PEAKMAIL_GOOGLE_CLIENT_SECRET. Without them, a
# Gmail account can still sign in with your own Google Cloud client; see "The
# Google OAuth client" in README.md.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
id=com.fablepeak.peakmail
bin="$HOME/.local/bin"
share="${XDG_DATA_HOME:-$HOME/.local/share}"
entry="$share/applications/$id.desktop"
icon="$share/icons/hicolor/256x256/apps/$id.png"

build=1
uninstall=0
for arg in "$@"; do
	case "$arg" in
		--no-build) build=0 ;;
		--uninstall) uninstall=1 ;;
		*) echo "install-linux.sh: unknown option $arg" >&2; exit 1 ;;
	esac
done

# Tells the desktop to look again, where it has the tools to be told.
refresh() {
	command -v update-desktop-database >/dev/null && update-desktop-database "$share/applications" || true
	command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$share/icons/hicolor" || true
}

if [ "$uninstall" = "1" ]; then
	rm -f "$bin/peakmail" "$entry" "$icon"
	refresh
	echo "PeakMail is uninstalled. Your mail and accounts are where they were."
	exit 0
fi

if [ "$build" = "1" ]; then
	if [ -z "${PEAKMAIL_GOOGLE_CLIENT_ID:-}" ] || [ -z "${PEAKMAIL_GOOGLE_CLIENT_SECRET:-}" ]; then
		echo "no Google OAuth client: Gmail accounts will need their own to sign in."
		echo "  See \"The Google OAuth client\" in README.md."
	fi
	cargo build --release -p peakmail --manifest-path "$root/Cargo.toml"
fi

built="$root/target/release/peakmail"
if [ ! -x "$built" ]; then
	echo "install-linux.sh: nothing built at $built" >&2
	exit 1
fi

mkdir -p "$bin" "$(dirname "$entry")" "$(dirname "$icon")"
# Copied to a new name and then moved into place, so a PeakMail that is running
# keeps the file it started from rather than having it rewritten under it.
cp "$built" "$bin/peakmail.new"
chmod 755 "$bin/peakmail.new"
mv -f "$bin/peakmail.new" "$bin/peakmail"
cp "$root/crates/app/icons/peakmail.png" "$icon"
# By its full path, so it opens whether or not ~/.local/bin is on the PATH the
# desktop was started with.
sed "s|^Exec=peakmail |Exec=$bin/peakmail |" "$root/packaging/linux/$id.desktop" > "$entry"
refresh

echo "Installed $bin/peakmail"
case ":$PATH:" in
	*":$bin:"*) ;;
	*) echo "  $bin is not on your PATH, so type its full path to run it from a terminal." ;;
esac
