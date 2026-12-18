**Spool for Linux, in beta**, for Intel/AMD (x86_64) and ARM (aarch64).

**Changed since beta 4:**

- Gmail syncs much faster the first time, and with far less CPU. Gmail shows a
  message in every folder its labels name, All Mail included, and Spool used
  to download each of those copies separately. Now each message is downloaded
  once and copied into the other folders it belongs in. Mail you have already
  synced stays as it is.
- The message count moves as mail downloads, instead of only when a whole
  folder finishes, so a large first sync no longer looks stuck.
- Fixed a case where downloading older mail could keep fetching the same
  messages over and over.
- Pictures loaded from the web are kept in memory up to a limit, instead of
  for as long as Spool is open.

**Changed in beta 4:**

- An HTML signature arrives formatted, as you wrote it, even though messages
  here are written as text: the message goes out with an HTML version that is
  your text as typed with the signature in its place. Edit the signature in a
  message and it goes as plain text.

**Changed in beta 3:**

- A gear at the bottom of the sidebar opens Settings. `Ctrl+,` and `Ctrl+K`
  then "settings" still work.
- The sidebar's folder icons are drawn by Spool instead of borrowed from your
  fonts, so Inbox is no longer a colour emoji and Junk and Trash no longer
  share one oversized circle.
- In Settings, the signature box scrolls instead of spilling over the buttons
  below.

```
curl -fsSL https://github.com/wes/spool/releases/download/@TAG@/install.sh | sh
```

It installs for you alone, in `~/.local`, without root. Run it again to update;
add `-s -- --uninstall` after `sh` to remove it.

**You need** glibc 2.35 or newer (Ubuntu 22.04, Debian 12, or later) and a
Vulkan driver, which Mesa provides on most desktops. It runs on Wayland and X11.

**Known in this beta**

- Gmail's one-button Google sign-in may not be available. Use an app password,
  or [your own Google Cloud client](https://github.com/wes/spool#using-your-own-google-cloud-client).
- HTML mail uses Spool's simpler built-in renderer, and messages are written as
  text. There is no unread count on the dock icon.
- Spool tells you about a new version, but you install it with the command above.
- In UTM virtual machines on a Mac, the virtual GPU can crash Spool. Software
  Vulkan works there.

Please [report what breaks](https://github.com/wes/spool/issues), with your
distribution, desktop and graphics card.
