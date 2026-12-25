# PeakMail backlog

What is still to do, checked against the code of 0.3.0. Each entry is scoped to
be independently shippable.

The numbers are from the original list, written for Spool, the project PeakMail
is based on. They are kept so that older references still resolve; a number that
is missing here is done. The original list is in this file's history.

---

## Correctness

### 1. Reader shows the wrong message for the selected row — verify
The cause that was found, a race in the body loader when the selection went A,
B, A, is fixed: a completed load whose message is no longer selected is
discarded.

What is left is checking that against real mail, and finding any remaining
cause. Slow-loading messages (60KB+ marketing HTML) widen any remaining window,
so test with those.

## Mail

### 9. Sync drafts to the server
Drafts are saved on this computer and listed under Drafts in the sidebar. They
are not copied to the account's IMAP Drafts folder, so a message begun here
cannot be finished on a phone or in webmail, nor the other way round.

### OAuth for other providers
Google and Microsoft sign in through the browser. Everything else needs a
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

## Performance

### 30. The unified list has no index to sort by
One account's inbox is walked in date order off `idx_messages_mailbox_date`.
With several, no single index gives them in date order, so `Scope::Everything`
deliberately scans the table and sorts: the comment in `with_envelopes` puts
that at 30ms for the first page of a 150,000-message store, against 90ms for
going through the index and then sorting.

Two things to try: an index on `date_ts` alone, or walking each inbox's index
and merging the results. Measure the write cost of another index on `messages`
against the read win.

### 31. The unread filter has no index of its own
`m.flags & 1 = 0` cannot use an index on `flags`. In a single folder it is
tested while walking the date index; over several inboxes it is part of the
same scan as #30. A partial index on the expression, or a stored column, would
answer it.
