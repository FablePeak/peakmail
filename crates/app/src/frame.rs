//! What the desktop knows the app as.
//!
//! Windows are framed by the system on every platform PeakMail runs on.

/// How GNOME finds the name and icon to show for a window, and how Windows
/// groups notifications and taskbar buttons, so it has to match the name of
/// the `.desktop` file.
pub(crate) const APP_ID: &str = "com.fablepeak.peakmail";
