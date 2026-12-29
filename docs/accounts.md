# Accounts and signing in

## Connecting a real account

Press `ctrl-,` and go to **Accounts**. There are three kinds:

**Gmail** takes an *app password*: sixteen letters that Google makes for one app,
which you can take back without changing your own password.

1. Turn on [2-Step Verification](https://myaccount.google.com/signinoptions/twosv)
   for your Google account, if it is not on yet.
2. In PeakMail, pick *Gmail* and press **Make an App Password**. Google's page
   opens: give it a name, such as PeakMail, and copy the letters it shows.
3. Type your address, paste the letters, with or without the spaces, and press
   **Save**.

It sends, receives and does everything else there is to do. Two things to know:

- Google drops app passwords when you change your Google password. Make a new one
  and put it in under **Edit**.
- Google may not offer them for a work or school account, one with Advanced
  Protection, or one whose 2-Step Verification uses security keys only.

A build that has [a Google client](#the-google-oauth-client) shows **Sign in with
Google** instead: your browser opens, you approve, and that is the setup. The
account is saved under your name there, and its mail starts to arrive. If Google
shows a box for reading, composing and sending your mail, tick it. PeakMail
never sees your Google password, and access is revocable from your Google
account's security settings at any time. New mail also shows a little sooner this
way, within seconds rather than up to half a minute in the inbox and two minutes
elsewhere, because only this sign-in is good for
[asking Gmail what has changed](development.md). **Use an app password instead**
is beside the button.

**Outlook** is one button, **Sign in with Microsoft**, and your browser. Pick
*Outlook.com* for a personal account (outlook.com, hotmail.com, live.com,
msn.com) or *Microsoft 365* for a work or school one. Two things can be in the
way, and neither is in PeakMail:

- Outlook.com leaves IMAP off. Turn it on at outlook.com, under **Settings →
  Mail → Forwarding and IMAP**.
- An organization can require an administrator to approve an app, and can switch
  off IMAP or SMTP for its mailboxes. **Test connection**, under **Edit**, shows
  which of the two servers refused.

**Everything else** is a standard IMAP/SMTP server: host, port, SSL/TLS or
STARTTLS, and a password. **Test connection** authenticates against IMAP *and*
SMTP before you commit, so a wrong port or a rejected password shows up here
rather than three days later. Most providers reject your normal login password
over IMAP and want an app-specific password instead.

Nothing the app writes puts a secret in a config file. Passwords and OAuth
refresh tokens are encrypted to your Windows account, and on a Mac go to the
keychain (`security add-generic-password`),
under the service `peakmail`; `accounts.toml` keeps only servers and a note that
a credential exists. On platforms without a keychain PeakMail knows how to use,
they fall back to a `0600` file in the data directory, which is worse and says
so in the pane.

### The Google OAuth client

Google sign-in needs an OAuth client, and it belongs to *the app*, not to the
user — that is what makes setup one button instead of a trip to a cloud
console. A build with no client of its own asks for an app password, and takes
[a client of yours](#using-your-own-google-cloud-client) as well.

To give a build one: in the [Google Cloud console](https://console.cloud.google.com/apis/credentials),
enable the Gmail API and create an OAuth client of type **Desktop app**, then
set `PEAKMAIL_GOOGLE_CLIENT_ID` and `PEAKMAIL_GOOGLE_CLIENT_SECRET` — read at run
time if set, and otherwise baked in at compile time. Pasting them into
`BUILT_IN_CLIENT_ID` and `BUILT_IN_CLIENT_SECRET` in `crates/net/src/oauth.rs`
works too. The source ships with both empty: official builds have their
client injected by the release pipeline (see [RELEASING.md](../RELEASING.md)),
so a checkout of this repository builds without Google sign-in until you give
it a client of your own.

A desktop client's secret is not a secret in the usual sense; it ships inside
every copy of the app, so it cannot be kept, and OAuth calls such a client
*public* for exactly that reason. What protects the exchange is PKCE plus the
loopback redirect, both of which this flow uses: PeakMail opens a listener on an
OS-assigned port, sends the browser to Google with an S256 challenge, and
checks the `state` on the way back. The scope requested is
`https://mail.google.com/`, the only one that reaches IMAP and SMTP, along with
the address and the name, which fill in the account. The
refresh token goes to the keychain; the hour-long access token is kept in
memory and never written down.

### Using your own Google Cloud client

Google treats `https://mail.google.com/` as a *restricted* scope. Until an app
passes Google's review for it, only a limited number of people can sign in
with that app's client. If you are not one of them, or would rather your mail
went through a Google project you control, give the account a client of your
own. It takes about five minutes in the
[Google Cloud console](https://console.cloud.google.com/):

1. Create a project, or pick one you have.
2. Under **APIs & Services → Library**, turn on the **Gmail API**.
3. Open **Google Auth Platform**. The first time, it asks for an app name and
   a contact address; anything will do. For the audience, pick **External**,
   then add your Gmail address under **Audience → Test users**.
4. Under **Clients**, create a client with the application type
   **Desktop app**, and copy its client ID and client secret.
5. In PeakMail, open **Settings → Accounts** and choose the Gmail account (or add
   one). Click **Use your own Google Cloud client**, paste the two values, and
   press **Sign in with Google**. Google warns that it hasn't verified the
   app. The app is yours, so continue.

Two things worth knowing:

- **While the project's publishing status is Testing, Google ends the sign-in
  after 7 days**, and PeakMail asks you to sign in again. To stop that, press
  **Publish app** on the **Audience** page. For your own use there is nothing
  to submit: Google lets up to 100 people use an unverified app, and you
  click past the same warning once.
- **On Google Workspace**, choose **Internal** as the audience instead. Only
  accounts in your organization can use it, but there is no warning, no test
  user list, and no 7-day limit.

The client is stored per account, in the keychain next to that account's
sign-in, so other accounts keep using PeakMail's. A sign-in only works with the
client that made it, so changing the client, or going back to PeakMail's with
**Use PeakMail's client instead**, means pressing **Sign in with Google** again.

### The Microsoft client

Microsoft sign-in needs a client too, and a build without one asks for an
application ID in the pane. Registering an app takes a few minutes in the
[Microsoft Entra admin center](https://entra.microsoft.com/):

1. Under **App registrations**, press **New registration**. Any name will do.
2. For supported account types, choose the one with **any organizational
   directory and personal Microsoft accounts**. A narrower one shuts out the
   accounts it leaves off.
3. Under **Authentication**, add the platform **Mobile and desktop
   applications** with the redirect `http://localhost`, and turn on **Allow
   public client flows**.
4. Copy the **Application (client) ID** from the overview page. There is no
   secret to make: Microsoft refuses one from a desktop app.

Paste the ID in **Settings → Accounts**, or give it to a build in
`PEAKMAIL_MICROSOFT_CLIENT_ID`, read at run time if set and otherwise baked in at
compile time. `BUILT_IN_MICROSOFT_CLIENT_ID` in `crates/net/src/oauth.rs` works
too.

PeakMail asks for `IMAP.AccessAsUser.All` and `SMTP.Send` on
`outlook.office.com`, the address, and `offline_access`, without which the
sign-in would last an hour. Microsoft hands out a new refresh token with each
renewal, and PeakMail keeps the newest.

### The file

Still editable by hand, and `peakmail --write-config` writes a commented
example. The pane rewrites it when you change an account, which drops comments
— the header says so.

```toml
[[accounts]]
name = "Work"
email = "me@example.com"
auth = "password"                 # or "google-oauth", "microsoft-oauth"
imap_host = "imap.example.com"
imap_port = 993
imap_security = "tls"             # tls | starttls | plaintext
smtp_host = "smtp.example.com"
smtp_port = 465
smtp_security = "tls"
initial_limit = 2000

# With nothing else set, the password comes from where Settings kept it. An explicit
# source wins, for anyone who keeps credentials somewhere else. It is a command
# that prints the password; on Windows it runs through cmd. On a Mac:
# password_command = "security find-generic-password -s peakmail -a me@example.com -w"
# or on Linux:
# password_command = "secret-tool lookup service peakmail account me@example.com"
```

Presets for iCloud, Fastmail and Yahoo are written but commented out
in `crates/net/src/config.rs`; those accounts work today through *Other*, and
turning a preset back on is uncommenting it.

Sync is local-first: the first pass pulls the newest `initial_limit` messages
per folder (not a decade of archive before you can read today's mail), and
later passes download only what is above the highest UID stored, which is
usually nothing. They also ask for the flags of the messages already here, so
what you read, archive or delete elsewhere shows here too. `BODY.PEEK[]`
throughout, so syncing never marks mail read as a side effect.
