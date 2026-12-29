# PeakMail backlog

What is still to do, checked against the code of 0.4.4. Each entry is scoped to
be independently shippable.

The numbers are from the original list, written for Spool, the project PeakMail
is based on. They are kept so that older references still resolve; a number that
is missing here is done. The original list is in this file's history.

---

## Mail

### OAuth for other providers
Google and Microsoft sign in through the browser, and Gmail takes an app password as well,
which is the way in where a build has no Google client. Everything else needs a
password or an app password.

## Windows

Both of these were in Spool on macOS and were not carried over when the
interface moved to nsh.

- **The rich HTML editor.** An HTML message is written as text, with marks for
  bold, lists and links.
- **Dragging attachments out of the window**, into a folder or another app.

## Extensions

### 29. Retaining headers
The store keeps parsed mail, so `host::header` answers for nine header names and
returns `none` for everything else, including `List-Id` and every `X-` header,
which is most of what a mail rule wants to match on. `List-Unsubscribe` is
stored now, for the app's own unsubscribe button, but `host::header` does not
answer for it.

Closing this is a store change: a raw-header blob or a key/value table, written
at ingest. Worth deciding deliberately, since it grows every message on disk.
