# Connecting an account and using Mail

## Connecting

With no registered accounts, **Add Account…** opens a service chooser. Choose
**Gmail**, **Other Account · IMAP** or **Other Account · POP3**. Gmail initially
asks only for an email address and an app password. **Advanced Settings…** reveals
username and server overrides. Other services show separate **Incoming Mail** and
**Outgoing Mail** groups, with explicit TLS / STARTTLS selections. Selecting a
security mode fills its standard port; it remains editable.

**Connect** checks incoming authentication and SMTP AUTH before saving, then
starts the first receive automatically. It never sends a test email. Both
services currently use the same username/password; blank username uses the email
address. Up to 16 accounts can be registered.

**Accounts** lists registered accounts separately from the add-account flow.
Choose one to view its connection settings. **Remove Account…** names the account
and asks for confirmation; it removes the saved registration, not server messages.
To replace settings, remove the registration and add it again.

Gmail presets `imap.gmail.com:993` (TLS) and `smtp.gmail.com:587` (STARTTLS).
Use a Google **app password**, not the ordinary Google password. App passwords
require an eligible account with 2-Step Verification; some organization/security
policies disallow them. POP3 can be configured with `pop.gmail.com:995` after
enabling POP in Gmail's settings. Google OAuth login is **not implemented**:
a mochiOS Desktop OAuth client has not been registered yet. The future flow must
use the system browser, random-port loopback redirect, state and PKCE; no embedded
login page or deprecated out-of-band authorization code flow.

- [Google app passwords](https://support.google.com/accounts/answer/185833)
- [Gmail POP configuration](https://support.google.com/mail/answer/7104828)
- [Google native application OAuth](https://developers.google.com/identity/protocols/oauth2/native-app)

Select an account's mailbox and press **Get Mail**. With the combined mailbox
selected, receive targets the current sending account. Select an account-specific
mailbox to receive for that account explicitly.
Receive currently downloads that account's newest **100 Inbox messages**, up to
8 MiB per message and 32 MiB per receive. There is no background polling or older
mail pagination yet. Reading/searching/organizing uses the in-memory copy.

In the composer, **Save & Close** (or Escape) keeps the draft for this session
and returns to the previous page. The From / To / Subject rows and body share a
centered reading width in large windows, while shorter windows reduce row spacing
to preserve the editor. The footer occupies its own space below the editor.
To accepts comma-separated addresses through a native text field and shows the
recipient count; invalid nonempty input is identified after leaving the field.
Send stays disabled until the recipients pass the same parser used for delivery,
and remains disabled in the preview. Empty subjects remain allowed. Draft edits
are copied to the in-session draft record during editing; they are not persisted
across application restarts.

Click the **From** menu to choose an account; replies use the
received account, and each session draft remembers its sender. The From row has
its own selector, including in compact windows. **Send** submits to SMTP;
recipient addresses are comma-separated. SMTP acceptance is reported only after
the final DATA response. Delivery status cannot be inferred after a connection
loss there, so the UI reports an uncertain outcome and never automatically
retries. A successful submission does not guarantee recipient delivery.

## Interface

UI labels, status messages, errors and message fallbacks use English. Received
message content keeps its original language. The shared toolbar separates mailbox
navigation, receiving and composition on the left from message actions on the
right. Compact readers keep Back and message actions in the same toolbar.
Mailboxes and messages begin below one common header; folder title, count and
search no longer compete with toolbar commands for the message-list width.
A stable footer reserves room for status text without shifting panes when a job
starts or finishes. The message list uses 88px rows with shared paint/hit geometry;
the reading pane separates subject, sender metadata and message body. Its empty
state is centered in the available pane. Compose retains its native fields and
uses the same toolbar surface. Existing colors, fonts and icon assets are retained.
VK Symbols in the toolbar, folder
list and disclosure controls use the shared compact icon token (16 logical px)
instead of stretching to fill the control's allocation. Compose uses the same
field frames for paint and input; setup shares its field geometry too. Native
menus are used for choosing a sending account and organizing messages.
