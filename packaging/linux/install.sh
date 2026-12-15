#!/bin/sh
# Installs the newest Linux build of Spool, for this user alone:
#
#   curl -fsSL <this file> | sh
#   curl -fsSL <this file> | sh -s -- --uninstall
#
# No root. It writes ~/.local/bin/spool, an icon and a desktop entry, and runs
# nothing it downloads before checking it against the release's checksums. Run
# it again to update. Mail and accounts are never touched.
set -eu

repo=wes/spool
id=com.joedesigns.spool

fail() { echo "Spool: $*" >&2; exit 1; }

refresh() {
	if command -v update-desktop-database >/dev/null; then update-desktop-database "$share/applications" 2>/dev/null || true; fi
	if command -v gtk-update-icon-cache >/dev/null; then gtk-update-icon-cache -q -t "$share/icons/hicolor" 2>/dev/null || true; fi
}

# A function, so a download of this script cut short runs none of it.
main() {
	bin="$HOME/.local/bin"
	share="${XDG_DATA_HOME:-$HOME/.local/share}"
	entry="$share/applications/$id.desktop"
	icon="$share/icons/hicolor/256x256/apps/$id.png"

	case "${1:-}" in
		"") ;;
		--uninstall)
			rm -f "$bin/spool" "$entry" "$icon"
			refresh
			echo "Spool is uninstalled. Your mail and accounts are where they were."
			return ;;
		*) fail "unknown option $1" ;;
	esac

	[ "$(uname -s)" = Linux ] || fail "this installs the Linux build; for a Mac, see https://github.com/$repo"
	case "$(uname -m)" in
		x86_64 | amd64) arch=x86_64 ;;
		aarch64 | arm64) arch=aarch64 ;;
		*) fail "there is no build for $(uname -m)" ;;
	esac
	command -v curl >/dev/null || fail "curl is needed"
	command -v sha256sum >/dev/null || fail "sha256sum is needed"

	file=spool-linux-$arch.tar.gz
	# SPOOL_URL installs a particular release: the address its files are under.
	base=${SPOOL_URL:-}
	if [ -z "$base" ]; then
		found=$(curl -fsSL "https://api.github.com/repos/$repo/releases?per_page=30") || fail "could not reach GitHub"
		# Newest first, which is the order GitHub lists them in.
		base=$(printf '%s' "$found" | grep -o "https://github.com/$repo/releases/download/[^\"]*/$file" | head -n 1)
		base=${base%/*}
		[ -n "$base" ] || fail "no Linux release found"
	fi

	tmp=$(mktemp -d)
	trap 'rm -rf "$tmp"' EXIT
	echo "Downloading $base/$file"
	curl -fL --progress-bar -o "$tmp/$file" "$base/$file"
	curl -fsSL -o "$tmp/SHA256SUMS" "$base/SHA256SUMS"
	(cd "$tmp" && grep " $file\$" SHA256SUMS | sha256sum -c - >/dev/null) || fail "the download does not match its checksum"
	tar -C "$tmp" -xzf "$tmp/$file"
	from=$tmp/spool-linux-$arch

	missing=$(ldd "$from/spool" 2>&1 | grep 'not found' || true)
	if [ -n "$missing" ]; then
		echo "$missing" >&2
		fail "this system is missing the libraries above, or is too old (it needs glibc 2.35). Nothing was installed."
	fi

	mkdir -p "$bin" "${entry%/*}" "${icon%/*}"
	# Moved into place, so a Spool that is running keeps the file it started from.
	cp "$from/spool" "$bin/spool.new"
	chmod 755 "$bin/spool.new"
	mv -f "$bin/spool.new" "$bin/spool"
	cp "$from/$id.png" "$icon"
	sed "s|^Exec=spool |Exec=$bin/spool |" "$from/$id.desktop" > "$entry"
	refresh

	echo "Installed. Spool is in your app menu, or run $bin/spool"
}

main "$@"
