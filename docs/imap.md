# Credentials, IMAP behavior and verification

## Credentials and transport

Configuration and passwords are serialized into **Mail-owned Keychain items**
(`org.mochios.mail.account.v1`), never plaintext config or log files. Account
removal deletes the corresponding item. Credentials are obtained for each job,
held in zeroing containers and dropped when the job ends. Form password storage
uses ViewKit's sensitive input state and is transferred/cleared on submission.
The service must be unlocked; there is no bypass when it is unavailable or locked.

Linux uses host TCP. mochiOS uses the existing network.service TCP IPC protocol;
the adapter verifies the built-in service's security context, request IDs and
bounded replies. The service enforces `net.connect`; Keychain enforces its own
caller identity and access rights. No kernel/network-service changes are needed.
Both use the same mochiOS TLS client and certificate/time/hostname verification.
**The current OS TLS policy supports TLS 1.3 only**; TLS 1.2-only mail servers
are not compatible. No insecure fallback, certificate acceptance switch or
plaintext authentication mode is provided. STARTTLS must succeed and prefetched
plaintext at the upgrade boundary is rejected. SMTP repeats EHLO after upgrade.

Network, Keychain and MIME work run off the UI thread. Socket operations have
15-second timeouts and each transport a 120-second deadline; Linux host DNS
resolution follows the host resolver's timeout policy. Responses, lines, MIME
nesting/part counts and the total live message body store (64 MiB) are bounded.
HTML, scripts and remote images are never loaded. Server errors and credentials
are not logged or interpolated into error labels.

## IMAP read status and flags

Opening an unread IMAP message queues a `\Seen` update. **More → Mark as Read /
Mark as Unread** updates the same server flag. The displayed state and unread
count change after confirmation; the pending menu action is temporarily disabled.
**More → Flag Message / Remove Flag** similarly adds or removes `\Flagged` on
the server and changes the checkbox/list indicator only after confirmation.
Reading messages in quick succession queues each identity instead of dropping
updates. Reply text remains editable while these jobs run.

Each operation authenticates over the existing verified TLS connection path,
selects INBOX, checks UIDVALIDITY, fetches the requested UID's flags, and adds or
removes only the requested `\Seen` or `\Flagged` with `UID STORE +FLAGS.SILENT`
/ `-FLAGS.SILENT`. Other flags and keywords are not replaced. A final UID FETCH
confirms the actual state. Already-matching flags require no STORE. Flagging checks advertised PERMANENTFLAGS; if the server
does not allow permanent `\Flagged` updates, the operation fails explicitly.
A keyword wildcard `\*` does not authorize the predefined system flag. Missing
PERMANENTFLAGS uses the standard older-server default. Permissions are checked
again when updated responses advertise them. Read-only mailboxes, changed
UIDVALIDITY, missing UIDs, rejected operations and unconfirmed outcomes are
reported explicitly. There is
no automatic write retry after an uncertain outcome; use **Get Mail** to refresh.

Requests and replies are associated with the stable Keychain account ID and
UIDVALIDITY/UID, not the selected row or account-list position. Stale queued
requests and late responses cannot update a replacement message. Refresh takes
IMAP Seen and Flagged from the server even when a local archive action exists.
The shared bounded queue coalesces by account, message and flag, so changing read
status cannot overwrite a queued flagging change. POP3 and Linux sample
mailboxes retain session-local read/flag state. This follows
the [IMAP UID and STORE semantics](https://www.rfc-editor.org/rfc/rfc9051.html).

## Current limits

- Inbox receiving, IMAP read/flag status and SMTP sending are connected. Folder
  changes remain **session-local**. Inbox downloads use EXAMINE and BODY.PEEK;
  explicit read/flag changes use SELECT / UID STORE. POP3 requires
  UIDL and never issues DELE, including when local Trash is used.
- UIDVALIDITY + UID and account identity isolate IMAP messages; UIDL identifies
  POP messages. Refresh preserves session-local folder changes for retained
  identities, takes IMAP read/flag status from the server, and resets identities on
  UIDVALIDITY changes. Only the newest receive window is retained.
- Drafts, downloaded messages, local folder organization and the Sent display
  are session-only. IMAP read/flag status is retained by the server. SMTP does not
  currently append a copy to the server's Sent folder.
  Some providers, including Gmail, maintain their own sent copy.
- MIME/RFC 2047/2231 and Japanese charsets are decoded using mailparse.
  Only text/plain bodies are rendered. HTML-only mail displays an explicit
  unsupported notice. Attachment names are displayed; opening, saving and sending
  attachments are not implemented. Conversation grouping, reply threading headers,
  notification integration and remote folder discovery are still pending.
- `mmake preview-mail` starts the same executable-pinned, disposable Keychain
  daemon as the desktop preview unless an existing preview socket is supplied.
  **Preview account registrations disappear when that preview session ends**.
  Native account registrations persist in the user's encrypted vault. A standalone
  Mail preview no longer requires launching Keychain separately.

## Verification

Use `scripts/dev/preview-app.sh mail --test` with the workspace Cargo patches
(the root `mmake ui-test` target supplies them for all applications).
`mmake preview-mail` runs the UI; `mmake ui-check` builds the desktop preview.

Tests cover the responsive UI/navigation/drafts and native menus, account setup
steps, selective Gmail fields, nonoverlapping controls, credential validation,
sender-menu identity and bounded icon drawing, as well as IMAP
literal framing/UID matching, POP UIDL/dot unstuffing, SMTP multiline responses,
AUTH PLAIN/LOGIN and dot stuffing, uncertain delivery, command/header injection,
response bounds, Japanese MIME round trips, attachment names, recursive MIME
rejection, account identity and refresh state. Read synchronization tests cover
UIDVALIDITY, read-only/missing messages, exact Seen mutation, confirmation,
uncertain outcomes, queue coalescing, stale acknowledgments, account isolation
and typing during updates. Flagging tests also cover permanent-flag permissions,
add/remove requests, preservation of Seen and keywords, independent queued flags,
failure/retry behavior, exact flag tokens and refreshed/fresh mailbox state.
Local TLS tests exercise real
sockets, large encrypted writes, hostname/root rejection and STARTTLS boundaries.
No real account credentials or external test email are used. UI inspection and
real-service end-to-end login/delivery remain manual verification.

Standards: [IMAP](https://www.rfc-editor.org/rfc/rfc9051),
[POP3](https://www.rfc-editor.org/rfc/rfc1939),
[SMTP submission](https://www.rfc-editor.org/rfc/rfc6409).
