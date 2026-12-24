**PeakMail for Linux, in beta**, for Intel/AMD (x86_64) and ARM (aarch64).

**What's new in this release:**

@CHANGES@

```
curl -fsSL https://github.com/FablePeak/peakmail/releases/download/@TAG@/install.sh | sh
```

It installs for you alone, in `~/.local`, without root. Run it again to update;
add `-s -- --uninstall` after `sh` to remove it.

**You need** glibc 2.35 or newer (Ubuntu 22.04, Debian 12, or later) and a
Vulkan driver, which Mesa provides on most desktops. It runs on Wayland and X11.

**Known in this beta**

- Gmail's one-button Google sign-in may not be available. Use an app password,
  or [your own Google Cloud client](https://github.com/FablePeak/peakmail#using-your-own-google-cloud-client).
- HTML mail uses PeakMail's simpler built-in renderer, and messages are written as
  text. There is no unread count on the dock icon.
- PeakMail tells you about a new version, but you install it with the command above.
- In UTM virtual machines on a Mac, the virtual GPU can crash PeakMail. Software
  Vulkan works there.

Please [report what breaks](https://github.com/FablePeak/peakmail/issues), with your
distribution, desktop and graphics card.
