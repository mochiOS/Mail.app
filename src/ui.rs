use appcore::viewkit::theme::component_metrics::{account_form as ui_size, reading_panes};
use appcore::viewkit::theme::SpacingTokens as UiSpacing;
use crate::account_ui::{AccountForm, AccountPage, Provider};
use crate::backend::{self, Account, Error, Result};
#[cfg(test)]
use crate::layout::{MESSAGE_ROW_HEIGHT, STATUS_HEIGHT};
use crate::layout::{Layout, MailboxMetrics, Width};
use crate::model::{Folder, Mailbox, Model, Page};
use crate::protocol::ImapFlag;
#[cfg(test)]
use appcore::viewkit::draw_command::DrawCommand;
use appcore::viewkit::event::{
    ContextMenuItem, ContextMenuRequest, EventContext, EventResult, ViewEvent,
};
use appcore::viewkit::platform::{CursorIcon, Key, PointerButton};
use appcore::viewkit::view::{Constraints, MeasureContext, PaintContext};
use appcore::{localization::Language, prelude::*};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Action {
    Accounts,
    CloseAccounts,
    AddAccount,
    RemoveAccount(usize),
    ManageAccount(usize),
    ConfirmRemove(usize),
    ChooseProvider,
    AccountBack,
    Advanced,
    IncomingSecurityValue(backend::Security),
    SmtpSecurityValue(backend::Security),
    Preset(u8),
    Refresh,
    Send,
    Sender,
    Folders,
    CloseFolders,
    Box(Mailbox),
    Open(usize),
    Back,
    New,
    SaveDraft,
    ResumeDraft(usize),
    Reply,
    Forward,
    Archive,
    Delete,
    Flag,
    Unread,
    Expand(usize, usize),
    Details,
}
#[derive(Clone, Copy)]
enum Split {
    Sidebar,
    List,
}
struct Draft {
    language: Language,
    to: TextFieldInteractionState,
    subject: TextFieldInteractionState,
    body: TextEditorInteractionState,
    recipient_checked: Cell<bool>,
    subject_field: TextField,
    editor: TextEditor,
}
impl Draft {
    fn new(language: Language) -> Self {
        let to = TextFieldInteractionState::new();
        let subject = TextFieldInteractionState::new();
        let body = TextEditorInteractionState::new();
        let subject_field = TextField::with_interaction(subject.clone())
            .bordered(false)
            .placeholder(language.text("Add a subject", "件名を入力"));
        let editor = TextEditor::with_interaction(body.clone()).bordered(false);
        Self {
            language,
            to,
            subject,
            body,
            recipient_checked: Cell::new(false),
            subject_field,
            editor,
        }
    }
    fn recipient_invalid(&self) -> bool {
        self.recipient_checked.get()
            && !self.to.value().trim().is_empty()
            && crate::mime::recipients(&self.to.value()).is_err()
    }
    fn recipient_field(&self) -> TextField {
        TextField::with_interaction(self.to.clone())
            .bordered(false)
            .invalid(self.recipient_invalid())
            .placeholder("name@example.com")
    }
    fn recipient_hint(&self) -> String {
        match crate::mime::recipients(&self.to.value()) {
            Ok(addresses) => match self.language {
                Language::English if addresses.len() == 1 => "1 recipient".into(),
                Language::English => format!("{} recipients", addresses.len()),
                Language::Japanese => format!("宛先{}件", addresses.len()),
            },
            Err(_) if self.recipient_invalid() => self
                .language
                .text(
                    "Check email addresses.",
                    "メールアドレスを確認してください。",
                )
                .into(),
            Err(_) => self
                .language
                .text(
                    "Separate addresses with commas.",
                    "複数の宛先はカンマで区切ります。",
                )
                .into(),
        }
    }
}
#[derive(Clone)]
struct DraftRecord {
    sender: usize,
    to: String,
    subject: String,
    body: String,
}
struct Core {
    language: Language,
    model: RefCell<Model>,
    preview: Cell<bool>,
    form: AccountForm,
    worker: RefCell<Option<mpsc::Receiver<Result<Reply>>>>,
    sending: Cell<bool>,
    confirming_close: Cell<bool>,
    active_flag: RefCell<Option<FlagChange>>,
    flag_queue: RefCell<VecDeque<FlagChange>>,
    flag_error: Cell<Option<Error>>,
    status: RefCell<String>,
    accounts_loaded: Cell<bool>,
    sender: Cell<usize>,
    sender_menu: Cell<u64>,
    sender_menu_draft: Cell<Option<usize>>,
    pending: Rc<Cell<Option<Action>>>,
    buttons: RefCell<BTreeMap<Action, ButtonInteractionState>>,
    toolbar: ActionToolbarState<Action>,
    query: TextFieldInteractionState,
    search: TextField,
    list_scroll: RefCell<BTreeMap<Mailbox, ScrollState>>,
    body_scroll: RefCell<BTreeMap<usize, ScrollState>>,
    folders_scroll: ScrollState,
    account_scroll: ScrollState,
    drag: Cell<Option<Split>>,
    menu_id: Cell<u64>,
    menu_target: Cell<Option<usize>>,
    drafts: RefCell<BTreeMap<usize, DraftRecord>>,
    active_draft: Cell<Option<usize>>,
    next_draft: Cell<usize>,
    draft: Draft,
}
#[derive(Clone)]
struct FlagChange {
    account: Account,
    message: crate::protocol::ImapMessageId,
    flag: ImapFlag,
    enabled: bool,
}
impl FlagChange {
    fn same_update(&self, other: &Self) -> bool {
        self.account.id == other.account.id
            && self.message == other.message
            && self.flag == other.flag
    }
}
enum Job {
    Load,
    Flag(FlagChange),
    Add(backend::Credential),
    Remove(usize, Account),
    Sync(usize, Account),
    Send(usize, Account, DraftRecord),
}
enum Reply {
    Loaded(Vec<Account>),
    FlagChanged(FlagChange),
    Added(Account),
    Removed(usize),
    Synced(usize, Vec<(String, crate::model::Thread)>),
    Sent(usize, DraftRecord),
}
fn execute(job: Job) -> Result<Reply> {
    match job {
        Job::Load => backend::accounts().map(Reply::Loaded),
        Job::Flag(change) => {
            backend::set_flag(&change.account, change.message, change.flag, change.enabled)?;
            Ok(Reply::FlagChanged(change))
        }
        Job::Add(c) => backend::add(c).map(Reply::Added),
        Job::Remove(i, a) => backend::remove(a.id).map(|_| Reply::Removed(i)),
        Job::Sync(i, a) => {
            let decoded = backend::receive(&a)?
                .into_iter()
                .map(|m| crate::mime::decode(m, i, 0))
                .collect::<Result<Vec<_>>>()?;
            Ok(Reply::Synced(i, decoded))
        }
        Job::Send(i, a, d) => {
            backend::send(&a, &d.to, &d.subject, &d.body)?;
            Ok(Reply::Sent(i, d))
        }
    }
}
#[derive(Clone)]
pub struct MailView {
    core: Rc<Core>,
}
#[derive(Clone, Copy)]
enum Content {
    Folders,
    List,
    Reader,
}
struct Contents {
    core: Rc<Core>,
    kind: Content,
}
fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::new(x, y, w.max(0.0), h.max(0.0))
}
fn mail_pane_bounds(layout: &Layout) -> Option<Rect> {
    let first = layout.list.or(layout.reader)?;
    Some(rect(
        first.origin.x,
        first.origin.y,
        layout.bounds.origin.x + layout.bounds.size.width - first.origin.x,
        first.size.height,
    ))
}
fn line(b: Rect, c: &mut PaintContext<'_>) {
    Rectangle::new()
        .color(RectangleColor::Custom(c.theme.colors.border))
        .paint(b, c);
}
fn fill(b: Rect, color: Color, c: &mut PaintContext<'_>) {
    Rectangle::new()
        .color(RectangleColor::Custom(color))
        .paint(b, c);
}
impl Core {
    fn start(&self, job: Job) {
        // Sample accounts are UI fixtures, never service/Keychain identities.
        if self.preview.get() && !matches!(&job, Job::Add(_)) {
            *self.status.borrow_mut() = self
                .language
                .text(
                    "Preview · Sample messages. No email is sent.",
                    "プレビュー用のサンプルです。メールは送信されません。",
                )
                .into();
            return;
        }
        if self.worker.borrow().is_some() {
            return;
        }
        let starting_flag = matches!(&job, Job::Flag(_));
        self.sending.set(matches!(&job, Job::Send(..)));
        *self.active_flag.borrow_mut() = match &job {
            Job::Flag(c) => Some(c.clone()),
            _ => None,
        };
        let (tx, rx) = mpsc::channel();
        *self.worker.borrow_mut() = Some(rx);
        *self.status.borrow_mut() = match &job {
            Job::Flag(change) => {
                if self.flag_error.get().is_some() {
                    self.language.text("Some message updates failed. Use Get Mail to refresh. Updating remaining messages…", "一部のメールを更新できませんでした。残りのメールを更新しています。内容は「受信」で確認できます。").into()
                } else {
                    match change.flag {
                        ImapFlag::Seen => self
                            .language
                            .text("Updating read status…", "既読状態を更新しています…"),
                        ImapFlag::Flagged => self
                            .language
                            .text("Updating flag…", "フラグを更新しています…"),
                    }
                    .into()
                }
            }
            Job::Sync(_, a) => match self.language {
                Language::English => format!("Receiving mail for {}…", a.config.email),
                Language::Japanese => format!("{} のメールを受信しています…", a.config.email),
            },
            Job::Send(_, a, _) => match self.language {
                Language::English => format!("Sending from {}…", a.config.email),
                Language::Japanese => format!("{} から送信しています…", a.config.email),
            },
            _ => self.language.text("Connecting…", "接続しています…").into(),
        };
        if std::thread::Builder::new()
            .name("Mail network".into())
            .spawn(move || {
                let _ = tx.send(execute(job));
            })
            .is_err()
        {
            self.worker.borrow_mut().take();
            self.active_flag.borrow_mut().take();
            self.sending.set(false);
            if starting_flag {
                self.flag_error.set(Some(Error::Network));
            }
            *self.status.borrow_mut() = Error::Network.label(self.language).into();
        }
    }
    fn flag_pending(
        &self,
        account: [u8; 16],
        message: crate::protocol::ImapMessageId,
        flag: ImapFlag,
    ) -> bool {
        self.active_flag
            .borrow()
            .as_ref()
            .is_some_and(|c| c.account.id == account && c.message == message && c.flag == flag)
            || self
                .flag_queue
                .borrow()
                .iter()
                .any(|c| c.account.id == account && c.message == message && c.flag == flag)
    }
    fn queue_flag(&self, change: FlagChange) {
        if self.preview.get() {
            return;
        }
        if let Some(queued) = self
            .flag_queue
            .borrow_mut()
            .iter_mut()
            .find(|c| c.same_update(&change))
        {
            queued.enabled = change.enabled;
            return;
        }
        if self
            .active_flag
            .borrow()
            .as_ref()
            .is_some_and(|c| c.same_update(&change) && c.enabled == change.enabled)
        {
            return;
        }
        if self.flag_queue.borrow().len() >= 2000 {
            *self.status.borrow_mut() = self
                .language
                .text(
                    "Too many pending message updates. Wait for them to finish.",
                    "更新待ちのメールが多すぎます。処理の完了をお待ちください。",
                )
                .into();
            return;
        }
        if self.active_flag.borrow().is_none() && self.flag_queue.borrow().is_empty() {
            self.flag_error.set(None);
        }
        self.flag_queue.borrow_mut().push_back(change);
    }
    fn take_next_flag(&self) -> Option<FlagChange> {
        loop {
            let change = self.flag_queue.borrow_mut().pop_front()?;
            let m = self.model.borrow();
            let current = m
                .accounts
                .iter()
                .position(|a| a.id == change.account.id)
                .and_then(|i| m.remote_ids.get(&(i, change.message.key())));
            if current.is_some() {
                return Some(change);
            }
        }
    }
    fn start_next_flag(&self) {
        if self.worker.borrow().is_some() {
            return;
        }
        while let Some(change) = self.take_next_flag() {
            self.start(Job::Flag(change));
            if self.worker.borrow().is_some() {
                return;
            }
        }
    }
    fn poll(&self) {
        let result = self.worker.borrow().as_ref().map(|rx| rx.try_recv());
        let Some(result) = result else {
            return;
        };
        let result = match result {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(_) => Err(Error::Network),
        };
        self.worker.borrow_mut().take();
        self.sending.set(false);
        let was_flag = self.active_flag.borrow_mut().take().is_some();
        let mut receive_after_add = None;
        match result {
            Err(e) => {
                if was_flag {
                    self.flag_error.set(Some(e));
                }
                *self.status.borrow_mut() = e.label(self.language).into();
                if self.form.open.get() {
                    *self.form.feedback.borrow_mut() = e.label(self.language).into();
                }
            }
            Ok(reply) => {
                let mut m = self.model.borrow_mut();
                match reply {
                    Reply::FlagChanged(change) => {
                        if m.confirm_flag(
                            change.account.id,
                            change.message,
                            change.flag,
                            change.enabled,
                        ) {
                            *self.status.borrow_mut() = self.flag_error.get().map_or_else(
                                || {
                                    match change.flag {
                                        ImapFlag::Seen => self.language.text(
                                            "Read status updated.",
                                            "既読状態を更新しました。",
                                        ),
                                        ImapFlag::Flagged => self
                                            .language
                                            .text("Flag updated.", "フラグを更新しました。"),
                                    }
                                    .into()
                                },
                                |e| e.label(self.language).into(),
                            );
                        } else {
                            self.flag_error.set(Some(Error::MailboxChanged));
                            *self.status.borrow_mut() =
                                Error::MailboxChanged.label(self.language).into();
                        }
                    }
                    Reply::Loaded(accounts) => {
                        self.accounts_loaded.set(true);
                        m.accounts = accounts;
                        *self.status.borrow_mut() = if m.accounts.is_empty() {
                            ""
                        } else {
                            self.language.text(
                                "Choose a mailbox, then Get Mail to refresh it.",
                                "メールボックスを選び、「受信」で更新できます。",
                            )
                        }
                        .into();
                    }
                    Reply::Added(a) => {
                        self.close_draft();
                        if self.preview.replace(false) {
                            *m = Model::empty();
                            self.drafts.borrow_mut().clear();
                            self.accounts_loaded.set(true);
                        }
                        let index = m.accounts.len();
                        receive_after_add = Some(Job::Sync(index, a.clone()));
                        m.accounts.push(a);
                        m.switch(Mailbox {
                            account: Some(index),
                            folder: Folder::Inbox,
                        });
                        self.form.open.set(false);
                        self.sender.set(m.accounts.len() - 1);
                        *self.status.borrow_mut() = self
                            .language
                            .text("Account connected.", "アカウントに接続しました。")
                            .into();
                    }
                    Reply::Removed(i) => {
                        self.close_draft();
                        m.accounts.remove(i);
                        self.drafts.borrow_mut().retain(|_, d| d.sender != i);
                        for d in self.drafts.borrow_mut().values_mut() {
                            if d.sender > i {
                                d.sender -= 1;
                            }
                        }
                        self.draft.to.set_value("");
                        self.draft.subject.set_value("");
                        self.draft.body.set_value("");
                        m.threads.retain(|t| t.account != i);
                        for t in &mut m.threads {
                            if t.account > i {
                                t.account -= 1;
                            }
                        }
                        m.remote_ids = m
                            .remote_ids
                            .iter()
                            .filter(|((a, _), _)| *a != i)
                            .map(|((a, k), id)| {
                                ((if *a > i { *a - 1 } else { *a }, k.clone()), *id)
                            })
                            .collect();
                        m.selected = None;
                        m.mailbox = Mailbox::default();
                        self.form
                            .page
                            .set(if self.preview.get() || m.accounts.is_empty() {
                                AccountPage::Choose
                            } else {
                                AccountPage::List
                            });
                        self.sender.set(0);
                        *self.status.borrow_mut() = self
                            .language
                            .text(
                                "Account removed. Messages on the server are unchanged.",
                                "アカウントを削除しました。サーバー上のメールは残っています。",
                            )
                            .into();
                    }
                    Reply::Synced(i, messages) => {
                        *self.status.borrow_mut() = match m.merge(i, messages) {
                            Ok(n) => match self.language {
                                Language::English => {
                                    format!("{} — {n} messages received", m.account_label(i))
                                }
                                Language::Japanese => {
                                    format!("{} のメールを{n}件受信しました", m.account_label(i))
                                }
                            },
                            Err(e) => e.label(self.language).into(),
                        };
                    }
                    Reply::Sent(i, d) => {
                        let id = m.threads.iter().map(|t| t.id).max().unwrap_or(0) + 1;
                        let email = m.accounts[i].config.email.clone();
                        m.threads.insert(
                            0,
                            crate::model::Thread {
                                id,
                                account: i,
                                subject: d.subject,
                                snippet: d.body.chars().take(160).collect(),
                                time: self.language.text("Sent", "送信済み").into(),
                                unread: false,
                                flagged: false,
                                folder: Folder::Sent,
                                messages: vec![crate::model::Message {
                                    sender: email.clone(),
                                    address: email,
                                    recipient: d.to,
                                    date: self.language.text("Sent", "送信済み").into(),
                                    body: d.body,
                                }],
                                attachment: None,
                            },
                        );
                        if let Some(id) = self.active_draft.take() {
                            self.drafts.borrow_mut().remove(&id);
                        }
                        self.draft.to.set_value("");
                        self.draft.subject.set_value("");
                        self.draft.body.set_value("");
                        m.page = Page::List;
                        *self.status.borrow_mut() = self
                            .language
                            .text(
                                "Message accepted by the mail server.",
                                "サーバーがメールを受け付けました。",
                            )
                            .into();
                    }
                }
            }
        }
        if let Some(job) = receive_after_add {
            self.start(job);
        }
        self.start_next_flag();
    }
    // Detach the editor before another mailbox can change the default sender.
    fn close_draft(&self) {
        self.save_draft();
        self.active_draft.set(None);
    }
    fn save_draft(&self) {
        if let Some(id) = self.active_draft.get() {
            self.drafts.borrow_mut().insert(
                id,
                DraftRecord {
                    sender: self.sender.get(),
                    to: self.draft.to.value(),
                    subject: self.draft.subject.value(),
                    body: self.draft.body.value(),
                },
            );
        }
    }
    fn begin_draft(&self, to: String, subject: String, body: String) {
        let id = self.next_draft.get();
        self.next_draft.set(id + 1);
        self.active_draft.set(Some(id));
        self.draft.recipient_checked.set(false);
        if self.worker.borrow().is_none() && self.flag_error.get().is_none() {
            self.status.borrow_mut().clear();
        }
        self.draft.to.set_value(to);
        self.draft.subject.set_value(subject);
        self.draft.body.set_value(body);
        self.save_draft();
    }
    fn button(&self, label: &str, action: Action) -> Button {
        let state = self.buttons.borrow_mut().entry(action).or_default().clone();
        let pending = self.pending.clone();
        Button::with_interaction_and_label(state, label)
            .size(ButtonSize::Small)
            .style(ButtonStyle::Ghost)
            .accessibility_label(label)
            .on_click(move || pending.set(Some(action)))
    }
    fn new_message_button(&self, compact: bool) -> Button {
        self.button(
            if compact {
                self.language.text("New", "新規")
            } else {
                self.language.text("New Message", "新規メール")
            },
            Action::New,
        )
        .accessibility_label(self.language.text("New Message", "新規メール"))
        .leading_symbol(SymbolName::Pencil)
        .style(ButtonStyle::Standard)
    }
    fn icon(&self, symbol: SymbolName, label: &str, action: Action) -> Button {
        self.button("", action)
            .leading_symbol(symbol)
            .accessibility_label(label)
    }
    fn scroll(self: &Rc<Self>, kind: Content) -> Scroll {
        let state = match kind {
            Content::Folders => self.folders_scroll.clone(),
            Content::List => {
                let key = self.model.borrow().mailbox;
                self.list_scroll
                    .borrow_mut()
                    .entry(key)
                    .or_default()
                    .clone()
            }
            Content::Reader => {
                let id = self.model.borrow().selected.unwrap_or(0);
                self.body_scroll.borrow_mut().entry(id).or_default().clone()
            }
        };
        Scroll::new(state)
            .reserve_vertical_scrollbar_space()
            .content(Contents {
                core: self.clone(),
                kind,
            })
    }
    #[cfg(test)]
    fn layout(&self, b: Rect) -> Layout {
        let theme = Theme::current();
        self.mailbox_layout(b, MailboxMetrics::new(&theme, &theme.typography, 1.0))
    }

    fn mailbox_layout(&self, b: Rect, metrics: MailboxMetrics) -> Layout {
        let m = self.model.borrow();
        // A stable footer prevents receiving/flag updates from shifting the panes.
        let content = if m.page != Page::Compose {
            rect(
                b.origin.x,
                b.origin.y,
                b.size.width,
                b.size.height - metrics.status_height,
            )
        } else {
            b
        };
        Layout::new(
            content,
            m.page,
            m.sidebar_hidden,
            m.sidebar_width,
            m.list_width,
            metrics,
        )
    }
    fn ids(&self) -> Vec<usize> {
        self.model.borrow().visible(&self.query.value())
    }
    fn apply(&self, action: Action, wide: bool) {
        let mut m = self.model.borrow_mut();
        match action {
            Action::Accounts => {
                if m.accounts.is_empty()
                    && !self.accounts_loaded.get()
                    && self.worker.borrow().is_none()
                {
                    self.start(Job::Load);
                }
                self.account_scroll.reset();
                self.form.clear_secret();
                self.form.feedback.borrow_mut().clear();
                self.form
                    .page
                    .set(if self.preview.get() || m.accounts.is_empty() {
                        AccountPage::Choose
                    } else {
                        AccountPage::List
                    });
                self.form.open.set(true);
                m.folders_open = false;
            }
            Action::CloseAccounts => {
                self.form.clear_secret();
                self.form.open.set(false);
            }
            Action::ChooseProvider => {
                self.form.page.set(AccountPage::Choose);
                self.form.feedback.borrow_mut().clear();
                self.account_scroll.reset();
            }
            Action::AccountBack => {
                self.form.clear_secret();
                self.form.feedback.borrow_mut().clear();
                self.form.page.set(match self.form.page.get() {
                    AccountPage::Details => AccountPage::Choose,
                    AccountPage::Remove(i) => AccountPage::Manage(i),
                    _ => AccountPage::List,
                });
                self.account_scroll.reset();
            }
            Action::Preset(kind) => {
                self.form.preset(kind);
                self.account_scroll.reset();
            }
            Action::Advanced => self.form.advanced.set(!self.form.advanced.get()),
            Action::IncomingSecurityValue(value) => {
                self.form.incoming_security.set(value);
                self.form
                    .set_incoming_port(if value == backend::Security::Tls {
                        if self.form.protocol.get() == backend::Protocol::Pop3 {
                            995
                        } else {
                            993
                        }
                    } else if self.form.protocol.get() == backend::Protocol::Pop3 {
                        110
                    } else {
                        143
                    });
            }
            Action::SmtpSecurityValue(value) => {
                self.form.smtp_security.set(value);
                self.form.set_smtp_port(if value == backend::Security::Tls {
                    465
                } else {
                    587
                });
            }
            Action::ManageAccount(i) => {
                self.form.page.set(AccountPage::Manage(i));
                self.account_scroll.reset();
                self.form.feedback.borrow_mut().clear();
            }
            Action::ConfirmRemove(i) => {
                self.form.page.set(AccountPage::Remove(i));
                self.account_scroll.reset();
            }
            Action::AddAccount => {
                if self.worker.borrow().is_some() {
                    return;
                }
                match self.form.credential() {
                    Ok(c) => {
                        self.form.clear_secret();
                        self.start(Job::Add(c));
                    }
                    Err(e) => {
                        if self.form.feedback.borrow().is_empty() {
                            *self.form.feedback.borrow_mut() = e.label(self.language).into();
                        }
                    }
                }
            }
            Action::RemoveAccount(i) => {
                if let Some(a) = m.accounts.get(i).cloned() {
                    self.start(Job::Remove(i, a));
                }
            }
            Action::Refresh => {
                if let Some((i, a)) = m
                    .mailbox
                    .account
                    .or(Some(self.sender.get()))
                    .and_then(|i| m.accounts.get(i).cloned().map(|a| (i, a)))
                {
                    self.start(Job::Sync(i, a));
                }
            }
            Action::Sender => {}
            Action::Send => {
                if let Some(a) = m.accounts.get(self.sender.get()).cloned() {
                    let d = DraftRecord {
                        sender: self.sender.get(),
                        to: self.draft.to.value(),
                        subject: self.draft.subject.value(),
                        body: self.draft.body.value(),
                    };
                    if crate::mime::recipients(&d.to).is_err() {
                        self.draft.recipient_checked.set(true);
                        *self.status.borrow_mut() = Error::Invalid.label(self.language).into();
                        return;
                    }
                    self.save_draft();
                    self.start(Job::Send(self.sender.get(), a, d));
                }
            }
            Action::Folders => {
                if wide {
                    m.sidebar_hidden = !m.sidebar_hidden;
                } else {
                    m.folders_open = !m.folders_open;
                }
            }
            Action::CloseFolders => m.folders_open = false,
            Action::Box(mailbox) => m.switch(mailbox),
            Action::Open(id) => {
                let remote = m.imap_identity(id);
                let unread = m.thread(id).is_some_and(|t| t.unread);
                m.open(id);
                if let Some((account, message)) = remote {
                    // Opening again after a queued mark-unread means read it.
                    let desired = self
                        .flag_queue
                        .borrow()
                        .iter()
                        .rev()
                        .find(|c| {
                            c.account.id == account.id
                                && c.message == message
                                && c.flag == ImapFlag::Seen
                        })
                        .map(|c| !c.enabled)
                        .or_else(|| {
                            self.active_flag
                                .borrow()
                                .as_ref()
                                .filter(|c| {
                                    c.account.id == account.id
                                        && c.message == message
                                        && c.flag == ImapFlag::Seen
                                })
                                .map(|c| !c.enabled)
                        })
                        .unwrap_or(unread);
                    if desired {
                        self.queue_flag(FlagChange {
                            account,
                            message,
                            flag: ImapFlag::Seen,
                            enabled: true,
                        });
                    }
                } else {
                    m.local_state.insert(id);
                }
                self.query.set_focused(false);
            }
            Action::Back => {
                m.page = Page::List;
            }
            Action::New => {
                self.save_draft();
                if let Some(account) = m.mailbox.account {
                    self.sender.set(account);
                }
                if m.page != Page::Compose {
                    m.previous_page = m.page;
                }
                self.begin_draft(String::new(), String::new(), String::new());
                m.page = Page::Compose;
                m.folders_open = false;
                self.query.set_focused(false);
            }
            Action::ResumeDraft(id) => {
                self.save_draft();
                if let Some(d) = self.drafts.borrow().get(&id).cloned() {
                    self.sender.set(d.sender);
                    self.draft.recipient_checked.set(false);
                    if self.worker.borrow().is_none() && self.flag_error.get().is_none() {
                        self.status.borrow_mut().clear();
                    }
                    self.draft.to.set_value(d.to);
                    self.draft.subject.set_value(d.subject);
                    self.draft.body.set_value(d.body);
                    self.active_draft.set(Some(id));
                    m.previous_page = Page::List;
                    m.page = Page::Compose;
                }
            }
            Action::SaveDraft => {
                m.page = m.previous_page;
                if self.worker.borrow().is_none() && self.flag_error.get().is_none() {
                    *self.status.borrow_mut() = self
                        .language
                        .text(
                            "Draft saved for this session.",
                            "このセッションの下書きに保存しました。",
                        )
                        .into();
                }
            }
            Action::Reply | Action::Forward => {
                self.save_draft();
                if let Some(t) = m.selected.and_then(|id| m.thread(id)) {
                    self.sender.set(t.account);
                    let to = if action == Action::Reply {
                        t.messages.last().unwrap().address.to_owned()
                    } else {
                        String::new()
                    };
                    let subject = format!(
                        "{}: {}",
                        if action == Action::Reply { "Re" } else { "Fwd" },
                        t.subject
                    );
                    let body = if action == Action::Forward {
                        format!(
                            "\n\n---------- Forwarded message ----------\n{}\n\n{}",
                            &t.subject,
                            t.messages.last().unwrap().body
                        )
                    } else {
                        String::new()
                    };
                    self.begin_draft(to, subject, body);
                    m.previous_page = Page::Reader;
                    m.page = Page::Compose;
                    self.query.set_focused(false);
                }
            }
            Action::Unread => {
                if let Some(id) = m.selected {
                    if let Some((account, message)) = m.imap_identity(id) {
                        if !self.flag_pending(account.id, message, ImapFlag::Seen) {
                            let unread = !m.thread(id).unwrap().unread;
                            self.queue_flag(FlagChange {
                                account,
                                message,
                                flag: ImapFlag::Seen,
                                enabled: !unread,
                            });
                        }
                    } else if let Some(t) = m.threads.iter_mut().find(|t| t.id == id) {
                        t.unread = !t.unread;
                        m.local_state.insert(id);
                    }
                }
            }
            Action::Flag => {
                if let Some(id) = m.selected {
                    if let Some((account, message)) = m.imap_identity(id) {
                        if !self.flag_pending(account.id, message, ImapFlag::Flagged) {
                            let enabled = !m.thread(id).unwrap().flagged;
                            self.queue_flag(FlagChange {
                                account,
                                message,
                                flag: ImapFlag::Flagged,
                                enabled,
                            });
                        }
                    } else if let Some(t) = m.threads.iter_mut().find(|t| t.id == id) {
                        t.flagged = !t.flagged;
                        m.local_state.insert(id);
                    }
                }
            }
            Action::Archive | Action::Delete => {
                if let Some(id) = m.selected {
                    m.local_state.insert(id);
                    if let Some(t) = m.threads.iter_mut().find(|t| t.id == id) {
                        match action {
                            Action::Archive => t.folder = Folder::Archive,
                            Action::Delete => t.folder = Folder::Trash,
                            _ => {}
                        }
                        if matches!(action, Action::Archive | Action::Delete) {
                            m.selected = None;
                            m.page = Page::List;
                        }
                    }
                }
            }
            Action::Expand(id, n) => {
                if !m.expanded.remove(&(id, n)) {
                    m.expanded.insert((id, n));
                }
            }
            Action::Details => {}
        }
        if m.page != Page::Compose {
            self.close_draft();
        }
        drop(m);
        self.start_next_flag();
    }
}
impl MailView {
    pub fn new() -> Self {
        let language = Language::current();
        #[cfg(test)]
        let model = Model::sample();
        #[cfg(not(test))]
        let model = Model::empty();
        #[cfg(all(target_os = "linux", not(test)))]
        if std::env::var("MOCHIOS_PREVIEW_MAIL_DEMO").as_deref() == Ok("1") {
            return Self::with_model(Model::preview(), true, language);
        }
        let view = Self::with_model(model, false, language);
        #[cfg(not(test))]
        view.core.start(Job::Load);
        view
    }
    fn with_model(model: Model, preview: bool, language: Language) -> Self {
        let query = TextFieldInteractionState::new();
        let search = TextField::with_interaction(query.clone())
            .placeholder(language.text("Search mail", "メールを検索"))
            .leading_symbol(SymbolName::Search);
        let view = Self {
            core: Rc::new(Core {
                language,
                model: RefCell::new(model),
                preview: Cell::new(preview),
                form: AccountForm::new(language),
                worker: RefCell::new(None),
                sending: Cell::new(false),
                confirming_close: Cell::new(false),
                active_flag: RefCell::new(None),
                flag_queue: RefCell::new(VecDeque::new()),
                flag_error: Cell::new(None),
                status: RefCell::new(if preview {
                    language
                        .text(
                            "Preview · Sample messages. No email is sent.",
                            "プレビュー用のサンプルです。メールは送信されません。",
                        )
                        .into()
                } else {
                    String::new()
                }),
                accounts_loaded: Cell::new(preview),
                sender: Cell::new(0),
                sender_menu: Cell::new(0x4d41494c10000000),
                sender_menu_draft: Cell::new(None),
                pending: Rc::new(Cell::new(None)),
                buttons: RefCell::new(BTreeMap::new()),
                toolbar: ActionToolbarState::new(),
                query,
                search,
                list_scroll: RefCell::new(BTreeMap::new()),
                body_scroll: RefCell::new(BTreeMap::new()),
                folders_scroll: ScrollState::new(),
                account_scroll: ScrollState::new(),
                drag: Cell::new(None),
                menu_id: Cell::new(0x4d41494c00000000),
                menu_target: Cell::new(None),
                drafts: RefCell::new(BTreeMap::new()),
                active_draft: Cell::new(None),
                next_draft: Cell::new(1),
                draft: Draft::new(language),
            }),
        };
        view
    }
    pub fn request_close(&self) -> bool {
        let core = &self.core;
        let language = core.language;
        if core.confirming_close.get() {
            return false;
        }
        if core.sending.get() {
            *core.status.borrow_mut() = language.text(
                "Wait for sending to finish before closing Mail.",
                "メールの送信が終わってから閉じてください。",
            ).into();
            return false;
        }
        core.save_draft();
        let has_content = core.drafts.borrow().values().any(|draft| {
            !draft.to.is_empty() || !draft.subject.is_empty() || !draft.body.is_empty()
        });
        if !has_content {
            return true;
        }

        core.confirming_close.set(true);
        let discard = Rc::clone(core);
        let cancel = Rc::clone(core);
        appcore::viewkit::request_confirmation_window(
            language.text("Discard unsent drafts?", "未送信の下書きを破棄しますか？"),
            language.text(
                "All drafts are temporary. Closing Mail will permanently delete them.",
                "メールを終了すると、編集中の内容と下書き一覧のメールがすべて失われます。",
            ),
            language.text("Discard and Quit", "破棄して終了"),
            language.text("Cancel", "キャンセル"),
            move || {
                discard.confirming_close.set(false);
                if !discard.sending.get() {
                    discard.drafts.borrow_mut().clear();
                    discard.active_draft.set(None);
                    request_quit();
                }
            },
            move || cancel.confirming_close.set(false),
        );
        false
    }

    pub fn title(&self) -> &'static str {
        self.core.language.text("Mail", "メール")
    }

    fn account_bounds(b: Rect) -> Rect {
        rect(
            b.origin.x + ((b.size.width - ui_size::PANEL_EXTENT) / 2.0).max(0.0),
            b.origin.y,
            b.size.width.min(ui_size::PANEL_EXTENT),
            b.size.height,
        )
    }
    fn account_height(&self) -> f32 {
        match self.core.form.page.get() {
            AccountPage::Details => self.core.form.height(),
            AccountPage::List => ui_size::LIST_BASE + self.core.model.borrow().accounts.len() as f32 * UiSpacing::DEFAULT.giant,
            _ => ui_size::LIST_HEIGHT,
        }
    }
    fn account_buttons(&self, b: Rect) -> Vec<(Rect, String, Action)> {
        let f = &self.core.form;
        let w = b.size.width;
        let m = self.core.model.borrow();
        let mut buttons = vec![(
            rect(b.origin.x + w - ui_size::ACTION_INSET_END, b.origin.y + ui_size::HEADER_TOP, ui_size::CLOSE_WIDTH, ui_size::HEADER_HEIGHT),
            self.core.language.text("Done", "完了").into(),
            Action::CloseAccounts,
        )];
        if f.page.get() != AccountPage::List
            && !(f.page.get() == AccountPage::Choose
                && (self.core.preview.get() || m.accounts.is_empty()))
        {
            buttons.push((
                rect(b.origin.x + UiSpacing::DEFAULT.extra_large, b.origin.y + ui_size::HEADER_TOP, ui_size::BACK_WIDTH, ui_size::HEADER_HEIGHT),
                self.core.language.text("Back", "戻る").into(),
                Action::AccountBack,
            ));
        }
        match f.page.get() {
            AccountPage::List => {
                for (i, a) in m.accounts.iter().enumerate() {
                    buttons.push((
                        rect(
                            b.origin.x + UiSpacing::DEFAULT.extra_large,
                            b.origin.y + ui_size::FIRST_ROW_Y + i as f32 * UiSpacing::DEFAULT.giant,
                            w - UiSpacing::DEFAULT.huge,
                            UiSpacing::DEFAULT.huge,
                        ),
                        a.config.email.clone(),
                        Action::ManageAccount(i),
                    ));
                }
                buttons.push((
                    rect(
                        b.origin.x + UiSpacing::DEFAULT.extra_large,
                        b.origin.y + ui_size::ADD_TOP + m.accounts.len() as f32 * UiSpacing::DEFAULT.giant,
                        ui_size::ADD_WIDTH,
                        ui_size::ACTION_HEIGHT,
                    ),
                    self.core
                        .language
                        .text("Add Account…", "アカウントを追加…")
                        .into(),
                    Action::ChooseProvider,
                ));
            }
            AccountPage::Choose => {
                for (i, (label, kind)) in [
                    ("Gmail", 0),
                    (
                        self.core
                            .language
                            .text("Other Account · IMAP", "その他のアカウント（IMAP）"),
                        1,
                    ),
                    (
                        self.core
                            .language
                            .text("Other Account · POP3", "その他のアカウント（POP3）"),
                        2,
                    ),
                ]
                .into_iter()
                .enumerate()
                {
                    buttons.push((
                        rect(
                            b.origin.x + UiSpacing::DEFAULT.extra_large,
                            b.origin.y + ui_size::PROVIDER_TOP + i as f32 * ui_size::PROVIDER_PITCH,
                            w - UiSpacing::DEFAULT.huge,
                            UiSpacing::DEFAULT.huge,
                        ),
                        label.into(),
                        Action::Preset(kind),
                    ));
                }
            }
            AccountPage::Details => {
                buttons.push((
                    rect(b.origin.x + UiSpacing::DEFAULT.extra_large, b.origin.y + ui_size::MANUAL_ACTION_Y, ui_size::MANUAL_WIDTH, ui_size::HEADER_HEIGHT),
                    if f.advanced.get() {
                        self.core
                            .language
                            .text("Hide Advanced Settings", "詳細設定を隠す")
                    } else {
                        self.core.language.text("Advanced Settings…", "詳細設定…")
                    }
                    .into(),
                    Action::Advanced,
                ));
                if f.expanded() {
                    for (y, selected, actions) in [
                        (
                            ui_size::INCOMING_OPTIONS,
                            f.incoming_security.get(),
                            [
                                Action::IncomingSecurityValue(backend::Security::Tls),
                                Action::IncomingSecurityValue(backend::Security::StartTls),
                            ],
                        ),
                        (
                            ui_size::OUTGOING_OPTIONS,
                            f.smtp_security.get(),
                            [
                                Action::SmtpSecurityValue(backend::Security::Tls),
                                Action::SmtpSecurityValue(backend::Security::StartTls),
                            ],
                        ),
                    ] {
                        let _ = selected;
                        let cell = (w - ui_size::OPTIONS_INSET) / 2.0;
                        for (i, label) in ["TLS", "STARTTLS"].into_iter().enumerate() {
                            buttons.push((
                                rect(
                                    b.origin.x + ui_size::OPTIONS_LEFT + i as f32 * cell,
                                    b.origin.y + y,
                                    cell - UiSpacing::DEFAULT.extra_small,
                                    UiSpacing::DEFAULT.double_extra_large,
                                ),
                                label.into(),
                                actions[i],
                            ));
                        }
                    }
                }
                buttons.push((
                    rect(
                        b.origin.x + w - ui_size::FIRST_ROW_Y,
                        b.origin.y + f.submit_y(),
                        ui_size::SECURITY_WIDTH,
                        UiSpacing::DEFAULT.double_extra_large,
                    ),
                    if self.core.worker.borrow().is_some() {
                        self.core.language.text("Connecting…", "接続しています…")
                    } else {
                        self.core.language.text("Connect", "接続")
                    }
                    .into(),
                    Action::AddAccount,
                ));
            }
            AccountPage::Manage(i) => {
                if m.accounts.get(i).is_some() {
                    buttons.push((
                        rect(b.origin.x + UiSpacing::DEFAULT.extra_large, b.origin.y + ui_size::LOGIN_ACTION_Y, ui_size::ACTION_WIDTH_LARGE, ui_size::ACTION_HEIGHT),
                        self.core
                            .language
                            .text("Remove Account…", "アカウントを削除…")
                            .into(),
                        Action::ConfirmRemove(i),
                    ));
                }
            }
            AccountPage::Remove(i) => {
                buttons.push((
                    rect(b.origin.x + UiSpacing::DEFAULT.extra_large, b.origin.y + ui_size::CONFIRM_Y, ui_size::CONFIRM_WIDTH, UiSpacing::DEFAULT.double_extra_large),
                    self.core.language.text("Cancel", "キャンセル").into(),
                    Action::AccountBack,
                ));
                buttons.push((
                    rect(b.origin.x + w - ui_size::CONFIRM_INSET, b.origin.y + ui_size::CONFIRM_Y, ui_size::ACTION_WIDTH_LARGE, UiSpacing::DEFAULT.double_extra_large),
                    self.core
                        .language
                        .text("Remove Account", "アカウントを削除")
                        .into(),
                    Action::RemoveAccount(i),
                ));
            }
        }
        buttons
    }
    fn account_button(&self, label: &str, action: Action) -> Button {
        let f = &self.core.form;
        let style = match action {
            Action::AddAccount => ButtonStyle::Accent,
            Action::RemoveAccount(_) => ButtonStyle::Danger,
            Action::Preset(_) | Action::ManageAccount(_) => ButtonStyle::Standard,
            _ => ButtonStyle::Ghost,
        };
        let selected = match action {
            Action::IncomingSecurityValue(v) => f.incoming_security.get() == v,
            Action::SmtpSecurityValue(v) => f.smtp_security.get() == v,
            _ => false,
        };
        let button = self
            .core
            .button(label, action)
            .style(if selected {
                ButtonStyle::Standard
            } else {
                style
            })
            .accessibility_selected(selected)
            .enabled(self.core.worker.borrow().is_none());
        if matches!(action, Action::Preset(_) | Action::ManageAccount(_)) {
            button.content(
                HStack::new()
                    .alignment(StackAlignment::Center)
                    .gap(StackGap::Small)
                    .child(Text::label(label).layout().flex_grow(1.0))
                    .child(Glyph(SymbolName::ChevronRight)),
            )
        } else {
            button
        }
    }
    fn account_panel(&self, b: Rect, c: &mut PaintContext<'_>) {
        Scroll::new(self.core.account_scroll.clone())
            .content(AccountContents {
                core: self.core.clone(),
            })
            .paint(b, c);
    }
    fn account_event(&self, b: Rect, e: &ViewEvent, c: &mut EventContext<'_>) -> EventResult {
        Scroll::new(self.core.account_scroll.clone())
            .content(AccountContents {
                core: self.core.clone(),
            })
            .handle_event(b, e, c)
    }
    fn account_content(&self, b: Rect, c: &mut PaintContext<'_>) {
        let b = Self::account_bounds(b);
        let f = &self.core.form;
        let m = self.core.model.borrow();
        let mut scope = AccessibilityNode::new(AccessibilityRole::Dialog, b);
        scope.focus_scope = true;
        scope.label = Some(
            self.core
                .language
                .text("Mail Accounts", "メールアカウント")
                .into(),
        );
        c.record_accessibility(scope);
        let (title, subtitle) = match f.page.get() {
            AccountPage::List => (
                self.core
                    .language
                    .text("Mail Accounts", "メールアカウント")
                    .to_owned(),
                self.core.language.text(
                    "Manage the accounts you use with Mail.",
                    "Mail で使うアカウントを管理します。",
                ),
            ),
            AccountPage::Choose => (
                self.core
                    .language
                    .text("Add an Account", "アカウントを追加")
                    .into(),
                self.core.language.text(
                    "Choose your email service to get started.",
                    "利用しているメールサービスを選んでください。",
                ),
            ),
            AccountPage::Details => (
                match self.core.language {
                    Language::English => format!("Connect {}", f.provider.get().title()),
                    Language::Japanese => format!("{} に接続", f.provider.get().title()),
                },
                if f.provider.get() == Provider::Gmail {
                    self.core.language.text(
                        "Enter your email address and Google app password.",
                        "メールアドレスと Google のアプリパスワードを入力してください。",
                    )
                } else {
                    self.core.language.text(
                        "Use the server settings from your email provider.",
                        "メールサービスが案内するサーバー設定を使ってください。",
                    )
                },
            ),
            AccountPage::Manage(_) => (
                self.core
                    .language
                    .text("Account Details", "アカウントの詳細")
                    .into(),
                self.core.language.text(
                    "Connection settings are stored in Keychain.",
                    "接続設定はキーチェーンに保存されます。",
                ),
            ),
            AccountPage::Remove(_) => (
                self.core
                    .language
                    .text("Remove this account?", "このアカウントを削除しますか？")
                    .into(),
                self.core.language.text(
                    "Messages on the server will not be deleted.",
                    "サーバー上のメールは削除されません。",
                ),
            ),
        };
        Text::styled(title, TextRole::TitleSmall).paint(
            rect(
                b.origin.x + UiSpacing::DEFAULT.extra_large,
                b.origin.y + ui_size::TITLE_TOP,
                b.size.width - UiSpacing::DEFAULT.huge,
                ui_size::HEADER_HEIGHT,
            ),
            c,
        );
        Text::caption(subtitle)
            .color(c.theme.colors.text_secondary)
            .paint(
                rect(
                    b.origin.x + UiSpacing::DEFAULT.extra_large,
                    b.origin.y + ui_size::SUBTITLE_TOP,
                    b.size.width - UiSpacing::DEFAULT.huge,
                    ui_size::SUBTITLE_HEIGHT,
                ),
                c,
            );
        match f.page.get() {
            AccountPage::Choose => {
                Text::caption(self.core.language.text(
                    "Gmail uses an app password. Google sign-in is not available yet.",
                    "Gmail にはアプリパスワードが必要です。Google でのログインには未対応です。",
                ))
                .color(c.theme.colors.text_secondary)
                .paint(
                    rect(
                        b.origin.x + UiSpacing::DEFAULT.extra_large,
                        b.origin.y + ui_size::WARNING_TOP,
                        b.size.width - UiSpacing::DEFAULT.huge,
                        ui_size::WARNING_HEIGHT,
                    ),
                    c,
                );
            }
            AccountPage::Details => {
                f.paint(b, c);
                Text::caption(self.core.language.text(
                    "Your password is saved securely in Keychain.",
                    "パスワードはキーチェーンに安全に保存されます。",
                ))
                .color(c.theme.colors.text_secondary)
                .paint(
                    rect(
                        b.origin.x + UiSpacing::DEFAULT.extra_large,
                        b.origin.y + f.submit_y() + ui_size::STATUS_GAP,
                        b.size.width - UiSpacing::DEFAULT.huge,
                        ui_size::HEADER_HEIGHT,
                    ),
                    c,
                );
            }
            AccountPage::Manage(i) => {
                if let Some(a) = m.accounts.get(i) {
                    for (n, (label, value)) in [
                        (
                            self.core.language.text("Email", "メールアドレス"),
                            a.config.email.clone(),
                        ),
                        (
                            self.core.language.text("Incoming", "受信サーバー"),
                            format!(
                                "{}:{} · {:?}",
                                a.config.incoming_host,
                                a.config.incoming_port,
                                a.config.incoming_security.label()
                            ),
                        ),
                        (
                            self.core.language.text("Outgoing", "送信サーバー"),
                            format!(
                                "{}:{} · {:?}",
                                a.config.smtp_host,
                                a.config.smtp_port,
                                a.config.smtp_security.label()
                            ),
                        ),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        Text::caption(label)
                            .color(c.theme.colors.text_secondary)
                            .paint(
                                rect(
                                    b.origin.x + UiSpacing::DEFAULT.extra_large,
                                    b.origin.y + ui_size::FIRST_LABEL + n as f32 * ui_size::FIELD_PITCH,
                                    b.size.width - UiSpacing::DEFAULT.huge,
                                    ui_size::LABEL_HEIGHT,
                                ),
                                c,
                            );
                        single(
                            &value,
                            TextRole::Body,
                            rect(
                                b.origin.x + UiSpacing::DEFAULT.extra_large,
                                b.origin.y + ui_size::FIRST_FIELD + n as f32 * ui_size::FIELD_PITCH,
                                b.size.width - UiSpacing::DEFAULT.huge,
                                UiSpacing::DEFAULT.extra_large,
                            ),
                            c,
                            c.theme.colors.text_primary,
                            false,
                        );
                    }
                }
            }
            AccountPage::Remove(i) => {
                if let Some(a) = m.accounts.get(i) {
                    Text::body(&a.config.email).paint(
                        rect(
                            b.origin.x + UiSpacing::DEFAULT.extra_large,
                            b.origin.y + ui_size::CONFIRM_TITLE,
                            b.size.width - UiSpacing::DEFAULT.huge,
                            ui_size::HEADER_HEIGHT,
                        ),
                        c,
                    );
                    Text::caption(self.core.language.text(
                        "This removes its saved credentials and downloaded messages from Mail.",
                        "保存した認証情報と取り込んだメールを、このアプリから削除します。",
                    ))
                    .color(c.theme.colors.text_secondary)
                    .paint(
                        rect(
                            b.origin.x + UiSpacing::DEFAULT.extra_large,
                            b.origin.y + ui_size::CONFIRM_BODY,
                            b.size.width - UiSpacing::DEFAULT.huge,
                            ui_size::BODY_HEIGHT,
                        ),
                        c,
                    );
                }
            }
            _ => {}
        }
        drop(m);
        for (frame, label, action) in self.account_buttons(b) {
            self.account_button(&label, action).paint(frame, c);
        }
        let feedback = if self.core.worker.borrow().is_some() {
            self.core.status.borrow().clone()
        } else {
            f.feedback.borrow().clone()
        };
        let y = if f.page.get() == AccountPage::Details {
            f.submit_y() + ui_size::FEEDBACK_GAP
        } else {
            self.account_height() - ui_size::FEEDBACK_BOTTOM
        };
        Text::caption(feedback)
            .color(c.theme.colors.text_secondary)
            .paint(
                rect(b.origin.x + UiSpacing::DEFAULT.extra_large, b.origin.y + y, b.size.width - UiSpacing::DEFAULT.huge, ui_size::FEEDBACK_HEIGHT),
                c,
            );
    }
    fn account_content_event(
        &self,
        b: Rect,
        e: &ViewEvent,
        c: &mut EventContext<'_>,
    ) -> EventResult {
        let b = Self::account_bounds(b);
        if self.core.worker.borrow().is_some() {
            return EventResult::Consumed;
        }
        let mut result = if self.core.form.page.get() == AccountPage::Details {
            self.core.form.event(b, e, c)
        } else {
            EventResult::Ignored
        };
        if matches!(
            e,
            ViewEvent::KeyPressed {
                key: Key::Escape,
                ..
            }
        ) {
            self.core.apply(Action::CloseAccounts, false);
            c.request_redraw_in(b);
            return EventResult::Consumed;
        }
        for (frame, label, action) in self.account_buttons(b) {
            result = result.merge(
                self.account_button(&label, action)
                    .handle_event(frame, e, c),
            );
        }
        if let Some(a) = self.core.pending.take() {
            self.core.apply(a, false);
        }
        c.request_redraw_in(b);
        result
    }
    fn folder_heading(&self, b: Rect, c: &mut MeasureContext<'_>) -> (Text, Rect) {
        let reserved = if self.core.model.borrow().folders_open {
            reading_panes::FOLDER_TITLE_RESERVED
        } else {
            UiSpacing::DEFAULT.double_extra_large
        };
        let label = Text::label(self.core.language.text("Mailboxes", "メールボックス"))
            .color(c.theme.colors.text_secondary);
        let width = (b.size.width - reserved).max(0.0);
        let height = label
            .measure(Constraints::loose(Size::new(width, b.size.height)), c)
            .height
            .max(UiSpacing::DEFAULT.extra_large);
        (
            label,
            rect(b.origin.x + UiSpacing::DEFAULT.large, b.origin.y + UiSpacing::DEFAULT.medium, width, height),
        )
    }

    fn folder_panel(&self, b: Rect, c: &mut PaintContext<'_>) {
        Surface::sidebar().paint(b, c);
        let (label, heading) = self.folder_heading(
            b,
            &mut MeasureContext {
                theme: c.theme,
                typography: c.typography,
                text_measurer: c.text_measurer,
            },
        );
        label.paint(heading, c);
        if self.core.model.borrow().folders_open {
            self.core
                .icon(
                    SymbolName::X,
                    self.core.language.text("Close", "閉じる"),
                    Action::CloseFolders,
                )
                .paint(
                    rect(
                        b.origin.x + b.size.width - UiSpacing::DEFAULT.triple_extra_large,
                        b.origin.y + UiSpacing::DEFAULT.small,
                        UiSpacing::DEFAULT.double_extra_large,
                        UiSpacing::DEFAULT.double_extra_large,
                    ),
                    c,
                );
        }
        self.core
            .scroll(Content::Folders)
            .paint(Layout::content(b, heading.size.height + UiSpacing::DEFAULT.extra_large), c);
    }
    // Paint and input use exactly the same controls and frames at every width.
    fn action_toolbar(&self, l: &Layout) -> ActionToolbar<Action> {
        let compact_reader = l.width == Width::Compact && l.reader.is_some();
        let navigation = if compact_reader {
            (
                SymbolName::ChevronLeft,
                self.core
                    .language
                    .text("Back to Messages", "メール一覧に戻る"),
                Action::Back,
            )
        } else {
            (
                SymbolName::List,
                self.core.language.text("Mailboxes", "メールボックス"),
                Action::Folders,
            )
        };
        let mut toolbar = ActionToolbar::new(self.core.toolbar.clone())
            .context_key(
                self.core
                    .model
                    .borrow()
                    .selected
                    .map_or(0, |id| (id as u64).wrapping_add(1)),
            )
            .leading(
                navigation.2,
                self.core.icon(navigation.0, navigation.1, navigation.2),
            );
        if !compact_reader {
            toolbar = toolbar.leading(
                Action::Refresh,
                self.core
                    .icon(
                        SymbolName::Refresh,
                        self.core.language.text("Get Mail", "受信"),
                        Action::Refresh,
                    )
                    .enabled(self.core.worker.borrow().is_none()),
            );
            if l.width != Width::Compact {
                toolbar = toolbar.leading(Action::New, self.core.new_message_button(false));
            }
        }
        if l.reader.is_some() {
            let active = self.core.model.borrow().selected.is_some();
            for (symbol, label, action) in [
                (
                    SymbolName::ArrowBackward,
                    self.core.language.text("Reply", "返信"),
                    Action::Reply,
                ),
                (
                    SymbolName::ArrowForward,
                    self.core.language.text("Forward", "転送"),
                    Action::Forward,
                ),
                (
                    SymbolName::Trash,
                    self.core.language.text("Move to Trash", "ゴミ箱に移動"),
                    Action::Delete,
                ),
                (
                    SymbolName::More,
                    self.core.language.text("More", "その他"),
                    Action::Details,
                ),
            ] {
                toolbar = toolbar.trailing(
                    action,
                    self.core.icon(symbol, label, action).enabled(active),
                );
            }
            if compact_reader {
                toolbar = toolbar.trailing(
                    Action::New,
                    self.core.icon(
                        SymbolName::Pencil,
                        self.core.language.text("New Message", "新規メール"),
                        Action::New,
                    ),
                );
            }
        }
        if !compact_reader {
            toolbar = toolbar.trailing(
                Action::Accounts,
                self.core
                    .button(
                        self.core.language.text("Accounts", "アカウント"),
                        Action::Accounts,
                    )
                    .enabled(self.core.worker.borrow().is_none()),
            );
        }
        toolbar
    }
    #[cfg(test)]
    fn toolbar_items(&self, l: &Layout) -> Vec<(Action, Rect, Button)> {
        let theme = Theme::current();
        let mut text = appcore::viewkit::typography::TextMeasurer::new();
        self.action_toolbar(l).into_visible_actions(
            l.toolbar(),
            &mut MeasureContext {
                theme: &theme,
                typography: &theme.typography,
                text_measurer: &mut text,
            },
        )
    }
    fn toolbar(&self, l: &Layout, c: &mut PaintContext<'_>) {
        Toolbar::new(self.action_toolbar(l)).paint(l.toolbar(), c);
    }
    fn list_header(&self, l: &Layout, b: Rect, c: &mut PaintContext<'_>) {
        let m = self.core.model.borrow();
        let count = if m.mailbox.folder == Folder::Drafts {
            self.core.drafts.borrow().len()
        } else {
            self.core.ids().len()
        };
        let summary = match (self.core.language, m.mailbox.folder) {
            (Language::English, Folder::Inbox) => {
                format!("{count} messages · {} unread", m.unread(m.mailbox.account))
            }
            (Language::English, _) => format!("{count} messages"),
            (Language::Japanese, Folder::Inbox) => {
                format!("{count}件（未読{}件）", m.unread(m.mailbox.account))
            }
            (Language::Japanese, _) => format!("{count}件"),
        };
        let compact = l.width == Width::Compact;
        let header = VStack::new()
            .alignment(StackAlignment::Stretch)
            .gap(StackGap::ExtraSmall)
            .child(
                Text::styled(
                    m.mailbox.folder.label(self.core.language),
                    if compact {
                        TextRole::TitleLarge
                    } else {
                        TextRole::TitleSmall
                    },
                )
                .single_line(true),
            )
            .child(
                Text::caption(summary)
                    .single_line(true)
                    .tone(TextTone::Secondary),
            );
        let search = l.search().unwrap();
        Padding::only(
            c.theme.spacing.small,
            c.theme.spacing.large,
            0.0,
            c.theme.spacing.large,
        )
        .content(header)
        .paint(
            rect(
                b.origin.x,
                b.origin.y,
                b.size.width,
                search.origin.y - b.origin.y - c.theme.spacing.small,
            ),
            c,
        );
        self.core.search.paint(search, c);
    }
    fn close_draft_button(&self) -> Button {
        self.core
            .button(
                self.core.language.text("Save & Close", "保存して閉じる"),
                Action::SaveDraft,
            )
            .leading_symbol(SymbolName::ChevronLeft)
            .accessibility_label(self.core.language.text(
                "Save draft for this session and close",
                "このセッションの下書きに保存して閉じる",
            ))
            .enabled(!self.core.sending.get())
    }
    fn send_button(&self) -> Button {
        let sending = self.core.sending.get();
        let button = self
            .core
            .button(
                if sending {
                    self.core.language.text("Sending…", "送信しています…")
                } else {
                    self.core.language.text("Send", "送信")
                },
                Action::Send,
            )
            .style(ButtonStyle::Accent)
            .enabled(
                !self.core.preview.get()
                    && !self.core.model.borrow().accounts.is_empty()
                    && self.core.worker.borrow().is_none()
                    && crate::mime::recipients(&self.core.draft.to.value()).is_ok(),
            );
        if sending {
            button
        } else {
            button.leading_symbol(SymbolName::ArrowTopRight)
        }
    }
    fn composer_header(&self, width: f32) -> HStack {
        HStack::new()
            .alignment(StackAlignment::Center)
            .gap(StackGap::Small)
            .child(self.close_draft_button().toolbar())
            .child(
                Text::label(if width >= ui_size::WIDE_THRESHOLD {
                    self.core.language.text("New Message", "新規メール")
                } else {
                    ""
                })
                .single_line(true)
                .alignment(TextAlignment::Center)
                .layout()
                .flex_grow(1.0),
            )
            .child(self.send_button().toolbar())
    }
    fn composer(&self, b: Rect, c: &mut PaintContext<'_>) {
        let frames = ComposeFrames::new(b);
        Surface::pane().paint(b, c);
        Toolbar::new(self.composer_header(b.size.width)).paint(frames.toolbar, c);
        for (label, frame) in [
            (self.core.language.text("From", "差出人"), frames.from),
            (self.core.language.text("To", "宛先"), frames.to),
            (self.core.language.text("Subject", "件名"), frames.subject),
        ] {
            self.core.draft.subject_field.label(label).paint(
                rect(
                    frames.body.origin.x,
                    frame.origin.y,
                    (frame.origin.x - frames.body.origin.x - c.theme.spacing.small).max(0.0),
                    frame.size.height,
                ),
                c,
            );
        }
        for y in [frames.to.origin.y - 1.0, frames.subject.origin.y + frames.subject.size.height + c.theme.spacing.extra_small] {
            line(
                rect(
                    frames.body.origin.x,
                    y,
                    frames.body.size.width,
                    1.0,
                ),
                c,
            );
        }
        self.sender_button().paint(frames.from, c);
        self.core.draft.recipient_field().paint(frames.to, c);
        Text::caption(self.core.draft.recipient_hint())
            .color(if self.core.draft.recipient_invalid() {
                c.theme.colors.destructive
            } else {
                c.theme.colors.text_secondary
            })
            .paint(frames.recipient_hint, c);
        self.core.draft.subject_field.paint(frames.subject, c);
        self.core.draft.editor.paint(frames.body, c);
        let status = self.core.status.borrow();
        let feedback = if status.is_empty() {
            if self.core.preview.get() {
                self.core.language.text(
                    "Preview · Sending is disabled.",
                    "プレビューでは送信できません。",
                )
            } else {
                self.core.language.text(
                    "Drafts are kept for this session.",
                    "下書きはこのセッション中に保持されます。",
                )
            }
        } else {
            status.as_str()
        };
        Toolbar::bottom(Text::metadata(feedback).single_line(true)).paint(frames.footer, c);
    }
    fn sender_button(&self) -> Button {
        let label = self
            .core
            .model
            .borrow()
            .account_label(self.core.sender.get())
            .to_owned();
        self.core
            .button(&label, Action::Sender)
            .enabled(
                self.core.worker.borrow().is_none()
                    && !self.core.model.borrow().accounts.is_empty(),
            )
            .accessibility_label(match self.core.language {
                Language::English => format!("From: {label}. Choose sending account"),
                Language::Japanese => format!("差出人：{label}。送信アカウントを選択"),
            })
            .content(
                HStack::new()
                    .alignment(StackAlignment::Center)
                    .gap(StackGap::Small)
                    .child(self.core.draft.subject_field.label(label).layout().flex_grow(1.0))
                    .child(Glyph(SymbolName::ChevronDown)),
            )
    }
    fn needs_account(&self) -> bool {
        let m = self.core.model.borrow();
        m.accounts.is_empty() && m.threads.is_empty()
    }
    fn welcome_bounds(b: Rect, theme: &Theme) -> Rect {
        let margin = theme.spacing.extra_large;
        let width = (b.size.width - 2.0 * margin)
            .max(0.0)
            .min(theme.layout.form_width);
        rect(
            b.origin.x + (b.size.width - width) * 0.5,
            b.origin.y,
            width,
            b.size.height,
        )
    }

    fn welcome_content(&self) -> VStack {
        let language = self.core.language;
        let mut content = VStack::new()
            .alignment(StackAlignment::Center)
            .distribution(StackDistribution::Center)
            .gap(StackGap::Medium)
            .child(
                Text::styled(
                    language.text("Welcome to Mail", "Mail へようこそ"),
                    TextRole::TitleSmall,
                )
                .alignment(TextAlignment::Center),
            )
            .child(
                Text::body(language.text(
                    "Add your email account to read and send messages.",
                    "メールを送受信するにはアカウントを追加してください。",
                ))
                .tone(TextTone::Secondary)
                .alignment(TextAlignment::Center),
            )
            .child(
                self.core
                    .button(
                        language.text("Add Account…", "アカウントを追加…"),
                        Action::Accounts,
                    )
                    .style(ButtonStyle::Accent)
                    .enabled(self.core.worker.borrow().is_none()),
            );
        let status = self.core.status.borrow();
        if !status.is_empty() {
            content = content.child(
                Text::caption(status.as_str())
                    .tone(TextTone::Secondary)
                    .alignment(TextAlignment::Center),
            );
        }
        content
    }

    fn welcome(&self, b: Rect, c: &mut PaintContext<'_>) {
        self.welcome_content()
            .paint(Self::welcome_bounds(b, c.theme), c);
    }
}
struct ComposeFrames {
    toolbar: Rect,
    #[cfg(test)]
    close: Rect,
    #[cfg(test)]
    send: Rect,
    from: Rect,
    to: Rect,
    recipient_hint: Rect,
    subject: Rect,
    body: Rect,
    footer: Rect,
}
impl ComposeFrames {
    fn new(b: Rect) -> Self {
        let theme = Theme::current();
        let layout = theme.layout;
        let spacing = theme.spacing;
        let inset = spacing.large;
        let form_width = b.size.width.min(layout.content_max_width);
        let left = b.origin.x + (b.size.width - form_width) * 0.5 + inset;
        let width = (form_width - inset * 2.0).max(0.0);
        let label = theme.typography.label.size * reading_panes::LABEL_EM;
        let row = layout.control_height + spacing.small;
        let field = |y| rect(left + label, y, width - label, layout.control_height);
        let from = field(b.origin.y + layout.top_bar_height + spacing.extra_small);
        let to = field(from.origin.y + row);
        let recipient_hint = rect(
            to.origin.x + spacing.small,
            to.origin.y + to.size.height,
            to.size.width - spacing.small,
            theme.typography.caption.line_height,
        );
        let subject = field(to.origin.y + row + recipient_hint.size.height);
        let footer = rect(
            b.origin.x,
            b.origin.y + (b.size.height - layout.status_bar_height).max(0.0),
            b.size.width,
            layout.status_bar_height.min(b.size.height),
        );
        let body_y = subject.origin.y + subject.size.height + spacing.medium;
        Self {
            toolbar: rect(b.origin.x, b.origin.y, b.size.width, layout.top_bar_height),
            #[cfg(test)]
            close: rect(b.origin.x + theme.toolbar_inset(), b.origin.y + (layout.top_bar_height - layout.control_height) * 0.5, layout.control_min_width, layout.control_height),
            #[cfg(test)]
            send: rect(b.origin.x + b.size.width - theme.toolbar_inset() - layout.control_min_width, b.origin.y + (layout.top_bar_height - layout.control_height) * 0.5, layout.control_min_width, layout.control_height),
            from,
            to,
            subject,
            recipient_hint,
            body: rect(left, body_y, width, footer.origin.y - body_y - spacing.small),
            footer,
        }
    }
}
struct AccountContents {
    core: Rc<Core>,
}
impl View for AccountContents {
    fn measure(&self, c: Constraints, _: &mut MeasureContext<'_>) -> Size {
        Size::new(
            c.maximum.width,
            MailView {
                core: self.core.clone(),
            }
            .account_height(),
        )
    }
    fn paint(&self, b: Rect, c: &mut PaintContext<'_>) {
        MailView {
            core: self.core.clone(),
        }
        .account_content(b, c);
    }
    fn handle_event(&self, b: Rect, e: &ViewEvent, c: &mut EventContext<'_>) -> EventResult {
        MailView {
            core: self.core.clone(),
        }
        .account_content_event(b, e, c)
    }
}
impl View for MailView {
    fn measure(&self, c: Constraints, _: &mut MeasureContext<'_>) -> Size {
        c.constrain(c.maximum)
    }
    fn paint(&self, b: Rect, c: &mut PaintContext<'_>) {
        self.core.poll();
        if self.core.worker.borrow().is_some() {
            c.request_redraw_at(Instant::now() + Duration::from_millis(50));
        }
        Surface::app().paint(b, c);
        if self.core.form.open.get() {
            self.account_panel(b, c);
            return;
        }
        if self.needs_account() {
            self.welcome(b, c);
            return;
        }
        let metrics = MailboxMetrics::new(c.theme, c.typography, c.text_measurer.font_scale());
        let l = self.core.mailbox_layout(b, metrics);
        // Junction cutouts reveal the same chrome as the toolbar and sidebar.
        Surface::sidebar().paint(b, c);
        if l.composer {
            self.composer(b, c);
            return;
        }
        if let Some(side) = l.sidebar {
            self.folder_panel(side, c);
        }
        if let Some(pane) = mail_pane_bounds(&l) {
            Surface::pane().in_container(b).paint_content(pane, c, |c| {
                if let Some(list) = l.list {
                    self.list_header(&l, list, c);
                    self.core
                        .scroll(Content::List)
                        .paint(l.list_body().unwrap(), c);
                }
                if let Some(reader) = l.reader {
                    if self.core.model.borrow().selected.is_some() {
                        self.core.scroll(Content::Reader).paint(reader, c);
                    } else {
                        VStack::new()
                            .alignment(StackAlignment::Center)
                            .distribution(StackDistribution::Center)
                            .gap(StackGap::Small)
                            .child(
                                Text::label(
                                    self.core
                                        .language
                                        .text("No Message Selected", "メールが選択されていません"),
                                )
                                .tone(TextTone::Secondary),
                            )
                            .child(
                                Text::caption(self.core.language.text(
                                    "Choose a message from the list.",
                                    "一覧からメールを選んでください。",
                                ))
                                .tone(TextTone::Secondary),
                            )
                            .paint(reader, c);
                    }
                }
            });
        }
        self.toolbar(&l, c);
        if let Some(frame) = l.floating_compose() {
            self.core.new_message_button(true).paint(frame, c);
        }
        let footer = rect(
            b.origin.x,
            b.origin.y + (b.size.height - metrics.status_height).max(0.0),
            b.size.width,
            metrics.status_height.min(b.size.height),
        );
        Toolbar::bottom(Text::metadata(self.core.status.borrow().clone()).single_line(true))
            .paint(footer, c);
        if self.core.model.borrow().folders_open {
            fill(b, c.theme.colors.text_primary.with_alpha(appcore::viewkit::theme::component_metrics::opacity::MODAL_SCRIM), c);
            let panel = rect(
                b.origin.x,
                b.origin.y,
                (b.size.width - UiSpacing::DEFAULT.triple_extra_large).clamp(0.0, ui_size::HEADING_MAX),
                b.size.height,
            );
            let mut scope = AccessibilityNode::new(AccessibilityRole::Dialog, panel);
            scope.focus_scope = true;
            scope.label = Some(
                self.core
                    .language
                    .text("Mailboxes", "メールボックス")
                    .into(),
            );
            c.record_accessibility(scope);
            self.folder_panel(panel, c);
            line(
                rect(
                    panel.origin.x + panel.size.width,
                    panel.origin.y,
                    1.0,
                    panel.size.height,
                ),
                c,
            );
        }
    }
    fn handle_event(&self, b: Rect, event: &ViewEvent, c: &mut EventContext<'_>) -> EventResult {
        if let ViewEvent::ContextMenuResult {
            request_id,
            command_id,
        } = event
        {
            if *request_id == self.core.sender_menu.get() {
                let same_draft = self.core.sender_menu_draft.take() == self.core.active_draft.get();
                if same_draft
                    && self.core.worker.borrow().is_none()
                    && self.core.model.borrow().page == Page::Compose
                {
                    if let Some(index) = command_id
                        .and_then(|id| id.checked_sub(1))
                        .map(|id| id as usize)
                        .filter(|i| *i < self.core.model.borrow().accounts.len())
                    {
                        self.core.sender.set(index);
                        self.core.save_draft();
                        c.request_redraw_in(b);
                    }
                }
                return EventResult::Consumed;
            }
        }
        if self.core.form.open.get() {
            return self.account_event(b, event, c);
        }
        if self.needs_account() {
            let bounds = Self::welcome_bounds(b, c.theme());
            let result = self.welcome_content().handle_event(bounds, event, c);
            if let Some(action) = self.core.pending.take() {
                self.core.apply(action, false);
                c.request_redraw_in(b);
            }
            return result;
        }
        let metrics = MailboxMetrics::measure(&c.measure_context());
        let l = self.core.mailbox_layout(b, metrics);
        if l.composer && self.core.sending.get() {
            return EventResult::Consumed;
        }
        if let ViewEvent::ContextMenuResult {
            request_id,
            command_id,
        } = event
        {
            if *request_id == self.core.menu_id.get() {
                if self.core.menu_target.take() == self.core.model.borrow().selected {
                    let action = match command_id {
                        Some(1) => Some(Action::Archive),
                        Some(2) => Some(Action::Flag),
                        Some(3) => Some(Action::Unread),
                        _ => None,
                    };
                    if let Some(action) = action {
                        self.core.apply(action, l.width == Width::Wide);
                        c.request_redraw_in(b);
                    }
                }
                return EventResult::Consumed;
            }
        }
        if let ViewEvent::KeyPressed { key, modifiers } = event {
            let action = match key {
                Key::Escape if self.core.model.borrow().folders_open => Some(Action::CloseFolders),
                Key::Escape if l.composer => Some(Action::SaveDraft),
                Key::Escape if l.width == Width::Compact && l.reader.is_some() => {
                    Some(Action::Back)
                }
                Key::Character('n' | 'N') if modifiers.shortcut() => Some(Action::New),
                Key::Character('f' | 'F') if modifiers.shortcut() && !l.composer => {
                    {
                        let mut m = self.core.model.borrow_mut();
                        m.page = Page::List;
                        m.folders_open = false;
                    }
                    self.core.query.set_focused(true);
                    self.core
                        .query
                        .set_selection(0..self.core.query.value().len());
                    c.request_redraw_in(b);
                    return EventResult::Consumed;
                }
                _ => None,
            };
            if let Some(action) = action {
                self.core.apply(action, l.width == Width::Wide);
                c.request_redraw_in(b);
                return EventResult::Consumed;
            }
        }
        // Drawer is modal: events never reach the mailbox beneath it.
        if self.core.model.borrow().folders_open {
            let panel = rect(
                b.origin.x,
                b.origin.y,
                (b.size.width - UiSpacing::DEFAULT.triple_extra_large).clamp(0.0, ui_size::HEADING_MAX),
                b.size.height,
            );
            if let ViewEvent::PointerPressed { position, .. } = event {
                if !panel.contains(*position) {
                    self.core.apply(Action::CloseFolders, false);
                    c.request_redraw_in(b);
                    return EventResult::Consumed;
                }
            }
            self.folder_event(panel, event, c);
            self.flush(&l, b, c);
            return EventResult::Consumed;
        }
        if !l.composer {
            let r = self.action_toolbar(&l).handle_event(l.toolbar(), event, c);
            if r.is_consumed() {
                self.flush(&l, b, c);
                return r;
            }
        }
        if l.composer {
            if self.core.sending.get() {
                return EventResult::Consumed;
            }
            let frames = ComposeFrames::new(b);
            let mut result = Toolbar::new(self.composer_header(b.size.width)).handle_event(
                frames.toolbar,
                event,
                c,
            );
            result = result.merge(self.sender_button().handle_event(frames.from, event, c));
            let recipient_focused = self.core.draft.to.is_focused();
            let before_to = self.core.draft.to.value();
            let before_subject = self.core.draft.subject.value();
            let before_body = self.core.draft.body.revision();
            result = result.merge(
                self.core
                    .draft
                    .recipient_field()
                    .handle_event(frames.to, event, c),
            );
            if recipient_focused && !self.core.draft.to.is_focused() {
                self.core.draft.recipient_checked.set(true);
                c.request_redraw_in(b);
            }
            let recipients_changed = before_to != self.core.draft.to.value();
            if recipients_changed {
                c.request_redraw_in(b);
            }
            result = result.merge(self.core.draft.subject_field.handle_event(
                frames.subject,
                event,
                c,
            ));
            result = result.merge(self.core.draft.editor.handle_event(frames.body, event, c));
            // Body snapshots are made only after edits, never for pointer/caret events.
            if recipients_changed
                || before_subject != self.core.draft.subject.value()
                || before_body != self.core.draft.body.revision()
            {
                self.core.save_draft();
            }
            self.flush(&l, b, c);
            return result;
        }
        if let Some(frame) = l.floating_compose() {
            if event.position().is_some_and(|p| frame.contains(p)) {
                self.core
                    .new_message_button(true)
                    .handle_event(frame, event, c);
                self.flush(&l, b, c);
                return EventResult::Consumed;
            }
        }
        if self.split_event(&l, event, c) {
            return EventResult::Consumed;
        }
        let mut result = EventResult::Ignored;
        if let Some(side) = l.sidebar {
            result = result.merge(self.folder_event(side, event, c));
        }
        if let Some(pane) = mail_pane_bounds(&l) {
            result = result.merge(Surface::pane().in_container(b).handle_content_event(
                pane,
                event,
                c,
                |event, c| {
                    let mut result = EventResult::Ignored;
                    if l.list.is_some() {
                        let query = self.core.query.value();
                        result = result.merge(self.core.search.handle_event(
                            l.search().unwrap(),
                            event,
                            c,
                        ));
                        if query != self.core.query.value() {
                            self.core.scroll(Content::List).state().reset();
                            let ids = self.core.ids();
                            let mut m = self.core.model.borrow_mut();
                            if m.selected.is_some_and(|id| !ids.contains(&id)) {
                                m.selected = None;
                            }
                            c.request_redraw_in(b);
                        }
                        result = result.merge(self.core.scroll(Content::List).handle_event(
                            l.list_body().unwrap(),
                            event,
                            c,
                        ));
                    }
                    if let Some(reader) = l.reader {
                        result = result.merge(
                            self.core
                                .scroll(Content::Reader)
                                .handle_event(reader, event, c),
                        );
                    }
                    result
                },
            ));
        }
        // Floating compose wins over the list below it, including its press capture.
        if let Some(frame) = l.floating_compose() {
            result = result.merge(
                self.core
                    .new_message_button(true)
                    .handle_event(frame, event, c),
            );
        }
        if self.flush(&l, b, c) {
            result = EventResult::Consumed;
        }
        result
    }
}
impl MailView {
    fn flush(&self, l: &Layout, b: Rect, c: &mut EventContext<'_>) -> bool {
        if let Some(a) = self.core.pending.take() {
            if a == Action::Sender {
                self.core
                    .sender_menu_draft
                    .set(self.core.active_draft.get());
                let m = self.core.model.borrow();
                self.core
                    .sender_menu
                    .set(self.core.sender_menu.get().wrapping_add(1));
                c.show_context_menu(ContextMenuRequest {
                    request_id: self.core.sender_menu.get(),
                    position: {
                        let from = ComposeFrames::new(b).from;
                        Point::new(from.origin.x, from.origin.y + from.size.height)
                    },
                    items: m
                        .accounts
                        .iter()
                        .enumerate()
                        .map(|(i, a)| ContextMenuItem {
                            command_id: i as u32 + 1,
                            label: a.config.email.clone(),
                            enabled: true,
                            checked: i == self.core.sender.get(),
                            destructive: false,
                            separator: false,
                        })
                        .collect(),
                });
            } else if a == Action::Details {
                if let Some(frame) = self.action_toolbar(l).action_bounds(
                    &Action::Details,
                    l.toolbar(),
                    &mut c.measure_context(),
                ) {
                    self.show_menu(
                        Point::new(frame.origin.x, frame.origin.y + frame.size.height),
                        c,
                    );
                }
            } else {
                self.core.apply(a, l.width == Width::Wide);
            }
            c.request_redraw_in(b);
            true
        } else {
            false
        }
    }
    fn show_menu(&self, position: Point, c: &mut EventContext<'_>) {
        let m = self.core.model.borrow();
        let Some(t) = m.selected.and_then(|id| m.thread(id)) else {
            return;
        };
        self.core.menu_target.set(Some(t.id));
        self.core
            .menu_id
            .set(self.core.menu_id.get().wrapping_add(1));
        c.show_context_menu(ContextMenuRequest {
            request_id: self.core.menu_id.get(),
            position,
            items: vec![
                ContextMenuItem {
                    command_id: 1,
                    label: self.core.language.text("Archive", "アーカイブ").into(),
                    enabled: t.folder != Folder::Archive,
                    checked: false,
                    destructive: false,
                    separator: false,
                },
                ContextMenuItem {
                    command_id: 2,
                    label: if t.flagged {
                        self.core.language.text("Remove Flag", "フラグを外す")
                    } else {
                        self.core.language.text("Flag Message", "フラグを付ける")
                    }
                    .into(),
                    enabled: m.imap_identity(t.id).is_none_or(|(a, key)| {
                        !self.core.flag_pending(a.id, key, ImapFlag::Flagged)
                    }),
                    checked: t.flagged,
                    destructive: false,
                    separator: false,
                },
                ContextMenuItem {
                    command_id: 3,
                    label: if t.unread {
                        self.core.language.text("Mark as Read", "既読にする")
                    } else {
                        self.core.language.text("Mark as Unread", "未読にする")
                    }
                    .into(),
                    enabled: m
                        .imap_identity(t.id)
                        .is_none_or(|(a, key)| !self.core.flag_pending(a.id, key, ImapFlag::Seen)),
                    checked: false,
                    destructive: false,
                    separator: false,
                },
            ],
        });
    }
    fn folder_event(&self, b: Rect, event: &ViewEvent, c: &mut EventContext<'_>) -> EventResult {
        let mut r = EventResult::Ignored;
        if self.core.model.borrow().folders_open {
            r = r.merge(
                self.core
                    .icon(
                        SymbolName::X,
                        self.core.language.text("Close", "閉じる"),
                        Action::CloseFolders,
                    )
                    .handle_event(
                        rect(
                            b.origin.x + b.size.width - UiSpacing::DEFAULT.triple_extra_large,
                            b.origin.y + UiSpacing::DEFAULT.small,
                            UiSpacing::DEFAULT.double_extra_large,
                            UiSpacing::DEFAULT.double_extra_large,
                        ),
                        event,
                        c,
                    ),
            );
        }
        let (_, heading) = self.folder_heading(b, &mut c.measure_context());
        r.merge(self.core.scroll(Content::Folders).handle_event(
            Layout::content(b, heading.size.height + UiSpacing::DEFAULT.extra_large),
            event,
            c,
        ))
    }
    fn split_event(&self, l: &Layout, event: &ViewEvent, c: &mut EventContext<'_>) -> bool {
        let Some(list) = l.list else { return false };
        if l.width == Width::Compact {
            return false;
        }
        let split_at = |p: Point| {
            if p.y < list.origin.y || p.y >= list.origin.y + list.size.height {
                return None;
            }
            if l.sidebar
                .is_some_and(|s| (p.x - s.origin.x - s.size.width).abs() < UiSpacing::DEFAULT.extra_small)
            {
                Some(Split::Sidebar)
            } else if (p.x - list.origin.x - list.size.width).abs() < UiSpacing::DEFAULT.extra_small {
                Some(Split::List)
            } else {
                None
            }
        };
        match event {
            ViewEvent::PointerPressed {
                position,
                button: PointerButton::Primary,
            } => {
                if let Some(split) = split_at(*position) {
                    self.core.drag.set(Some(split));
                    c.set_cursor(CursorIcon::EwResize);
                    return true;
                }
            }
            ViewEvent::PointerMoved { position } => {
                if let Some(split) = self.core.drag.get() {
                    let mut m = self.core.model.borrow_mut();
                    match split {
                        Split::Sidebar => {
                            m.sidebar_width = (position.x - l.bounds.origin.x).clamp(reading_panes::SIDEBAR_MIN, reading_panes::SIDEBAR_MAX)
                        }
                        Split::List => {
                            m.list_width = (position.x - list.origin.x).clamp(reading_panes::LIST_MIN, reading_panes::LIST_MAX)
                        }
                    };
                    c.set_cursor(CursorIcon::EwResize);
                    c.request_redraw_in(l.bounds);
                    return true;
                }
                if split_at(*position).is_some() {
                    c.set_cursor(CursorIcon::EwResize);
                }
            }
            ViewEvent::PointerReleased {
                button: PointerButton::Primary,
                ..
            }
            | ViewEvent::PointerLeft => {
                if self.core.drag.take().is_some() {
                    return true;
                }
            }
            _ => {}
        }
        false
    }
}
impl Contents {
    fn folders(&self, width: f32, theme: &Theme) -> VStack {
        let m = self.core.model.borrow();
        let mut stack = VStack::new()
            .alignment(StackAlignment::Stretch)
            .gap(StackGap::ExtraSmall);
        let mut accounts = vec![(
            None,
            self.core
                .language
                .text("All Accounts", "すべてのアカウント")
                .to_owned(),
        )];
        #[cfg(test)]
        if m.accounts.is_empty() {
            accounts.extend(
                crate::model::ACCOUNTS
                    .iter()
                    .enumerate()
                    .map(|(i, s)| (Some(i), s.to_string())),
            );
        }
        accounts.extend(
            m.accounts
                .iter()
                .enumerate()
                .map(|(i, a)| (Some(i), a.config.email.clone())),
        );
        for (account, title) in accounts {
            stack = stack.child(
                Padding::only(UiSpacing::DEFAULT.medium, UiSpacing::DEFAULT.medium, UiSpacing::DEFAULT.extra_small, UiSpacing::DEFAULT.medium)
                    .content(Text::caption(title).color(theme.colors.text_secondary)),
            );
            let folders: &[Folder] = if account.is_none() {
                &[
                    Folder::Inbox,
                    Folder::Unread,
                    Folder::Flagged,
                    Folder::Drafts,
                ]
            } else {
                &[Folder::Inbox, Folder::Sent, Folder::Archive, Folder::Trash]
            };
            for folder in folders {
                let mailbox = Mailbox {
                    account,
                    folder: *folder,
                };
                let symbol = match folder {
                    Folder::Inbox => SymbolName::Tray,
                    Folder::Unread => SymbolName::Mail,
                    Folder::Drafts => SymbolName::Pencil,
                    Folder::Trash => SymbolName::Trash,
                    Folder::Flagged => SymbolName::Bookmark,
                    Folder::Archive => SymbolName::Folder,
                    Folder::Sent => SymbolName::ArrowTopRight,
                };
                let action = Action::Box(mailbox);
                let interaction = self
                    .core
                    .buttons
                    .borrow_mut()
                    .entry(action)
                    .or_default()
                    .clone();
                let pending = self.core.pending.clone();
                let count = match folder {
                    Folder::Inbox | Folder::Unread => m.unread(account),
                    Folder::Drafts => self.core.drafts.borrow().len(),
                    _ => 0,
                };
                let language = self.core.language;
                let mut row = SidebarItem::with_interaction(interaction, folder.label(language))
                    .symbol(symbol)
                    .selected(m.mailbox == mailbox)
                    .wrap_label()
                    .on_select(move || pending.set(Some(action)));
                if count > 0 {
                    row = match folder {
                        Folder::Inbox | Folder::Unread => {
                            let description = match language {
                                Language::English => format!("{count} unread"),
                                Language::Japanese => format!("未読{count}件"),
                            };
                            row.trailing_badge(NotificationBadge::count(count, description))
                        }
                        _ => row.trailing(count.to_string()),
                    };
                }
                stack = stack.child(
                    Padding::symmetric(theme.spacing.small, 0.0)
                        .content(row)
                        .layout()
                        .width(width),
                );
            }
        }
        stack
    }

    fn reader(&self, width: f32, theme: &Theme) -> Padding<VStack> {
        let m = self.core.model.borrow();
        let mut stack = VStack::new()
            .alignment(StackAlignment::Stretch)
            .gap(StackGap::Medium);
        let Some(t) = m.selected.and_then(|id| m.thread(id)) else {
            return Padding::all(theme.spacing.extra_large).content(
                stack
                    .child(Text::styled(
                        self.core
                            .language
                            .text("No Message Selected", "メールが選択されていません"),
                        TextRole::TitleSmall,
                    ))
                    .child(
                        Text::body(self.core.language.text(
                            "Select a message to read it here.",
                            "ここに表示するメールを選んでください。",
                        ))
                        .color(theme.colors.text_secondary),
                    ),
            );
        };
        stack = stack.child(Text::styled(&t.subject, TextRole::TitleSmall));
        for (n, message) in t.messages.iter().enumerate() {
            if n + 1 < t.messages.len() {
                let expanded = m.expanded.contains(&(t.id, n));
                stack = stack.child(self.core.button(
                    &format!(
                        "{} · {}  {}",
                        &message.sender,
                        &message.date,
                        if expanded {
                            self.core.language.text("Close", "閉じる")
                        } else {
                            self.core
                                .language
                                .text("Show Earlier Message", "以前のメールを表示")
                        }
                    ),
                    Action::Expand(t.id, n),
                ));
                if !expanded {
                    continue;
                }
            }
            stack = stack
                .child(
                    HStack::new()
                        .alignment(StackAlignment::Center)
                        .gap(StackGap::Small)
                        .child(
                            Text::body_emphasized(&message.sender)
                                .layout()
                                .flex_grow(1.0),
                        )
                        .child(Text::caption(&message.date).color(theme.colors.text_secondary)),
                )
                .child(
                    Text::caption(match self.core.language {
                        Language::English => {
                            format!("{}\nTo: {}", message.address, message.recipient)
                        }
                        Language::Japanese => {
                            format!("{}\n宛先：{}", message.address, message.recipient)
                        }
                    })
                    .color(theme.colors.text_secondary),
                )
                .child(Divider::new())
                .child(Text::body(&message.body));
        }
        if let Some(name) = &t.attachment {
            stack = stack
                .child(Divider::new())
                .child(
                    HStack::new()
                        .gap(StackGap::Small)
                        .child(Glyph(SymbolName::File))
                        .child(Text::caption(name).layout().flex_grow(1.0)),
                )
                .child(
                    Text::caption(self.core.language.text(
                        "Attachment opening and saving are not yet available.",
                        "添付ファイルを開いたり保存したりする操作には未対応です。",
                    ))
                    .color(theme.colors.text_secondary),
                );
        }
        // A readable line length on large displays, without enclosing the message in a card.
        let margin = if width > ui_size::WIDE_FORM {
            (width - ui_size::FORM_MAX) / 2.0
        } else {
            theme.spacing.extra_large
        };
        Padding::symmetric(margin, theme.spacing.extra_large).content(stack)
    }
    fn mail_row(&self, id: usize, theme: &Theme) -> ListRow {
        let m = self.core.model.borrow();
        let t = m.thread(id).unwrap();
        let sender = t
            .messages
            .last()
            .map_or("", |message| message.sender.as_str());
        let label = format!(
            "{sender}, {}, {}{}",
            t.subject,
            t.time,
            if t.unread {
                self.core.language.text(", unread", "、未読")
            } else {
                ""
            }
        );
        let interaction = self
            .core
            .buttons
            .borrow_mut()
            .entry(Action::Open(id))
            .or_default()
            .clone();
        let pending = self.core.pending.clone();
        let mut heading = HStack::new()
            .alignment(StackAlignment::Center)
            .gap(StackGap::Small)
            .child(
                Text::body(sender)
                    .single_line(true)
                    .weight(if t.unread { 600 } else { 400 })
                    .layout()
                    .flex_grow(1.0)
                    .flex_shrink(1.0),
            )
            .child(
                Text::caption(&t.time)
                    .single_line(true)
                    .tone(TextTone::Secondary),
            );
        if t.unread {
            heading = heading.child(
                NotificationBadge::dot(self.core.language.text("Unread", "未読"))
                    .accessibility_hidden(true)
                    .layout()
                    .flex_shrink(0.0),
            );
        }
        let mut preview = HStack::new()
            .alignment(StackAlignment::Center)
            .gap(StackGap::Small)
            .child(
                Text::caption(&t.snippet)
                    .single_line(true)
                    .tone(TextTone::Secondary)
                    .layout()
                    .flex_grow(1.0)
                    .flex_shrink(1.0),
            );
        if t.flagged {
            preview = preview.child(Glyph(SymbolName::Bookmark));
        }
        if t.messages.len() > 1 {
            preview = preview.child(
                Text::caption(t.messages.len().to_string())
                    .single_line(true)
                    .tone(TextTone::Secondary),
            );
        }
        ListRow::with_interaction(interaction, label)
            .selected(m.selected == Some(id))
            .content(
                Padding::all(theme.list.row_padding).content(
                    VStack::new()
                        .alignment(StackAlignment::Stretch)
                        .gap(StackGap::ExtraSmall)
                        .child(heading)
                        .child(
                            Text::label(&t.subject)
                                .single_line(true)
                                .weight(if t.unread { 600 } else { 400 }),
                        )
                        .child(preview),
                ),
            )
            .on_select(move || pending.set(Some(Action::Open(id))))
    }
    fn messages(&self, theme: &Theme, row_height: f32) -> Box<dyn View> {
        let m = self.core.model.borrow();
        if m.mailbox.folder == Folder::Drafts {
            let drafts = self.core.drafts.borrow();
            if drafts.is_empty() {
                return empty_message_list(
                    self.core.language.text("No Drafts", "下書きはありません"),
                    theme,
                );
            }
            let mut list = List::new();
            for (id, draft) in drafts.iter().rev() {
                let id = *id;
                let title = if draft.subject.is_empty() {
                    self.core.language.text("(No Subject)", "（件名なし）")
                } else {
                    &draft.subject
                };
                let interaction = self
                    .core
                    .buttons
                    .borrow_mut()
                    .entry(Action::ResumeDraft(id))
                    .or_default()
                    .clone();
                let pending = self.core.pending.clone();
                list = list.row(
                    ListRow::with_interaction(interaction, title)
                        .subtitle(if draft.to.is_empty() {
                            self.core.language.text("No recipient", "宛先なし")
                        } else {
                            &draft.to
                        })
                        .on_select(move || pending.set(Some(Action::ResumeDraft(id))))
                        .height(row_height),
                );
            }
            return Box::new(list);
        }
        let ids = m.visible(&self.core.query.value());
        if ids.is_empty() {
            return empty_message_list(
                if self.core.query.value().is_empty() {
                    self.core.language.text("No Messages", "メールはありません")
                } else {
                    self.core
                        .language
                        .text("No Matching Messages", "一致するメールがありません")
                },
                theme,
            );
        }
        drop(m);
        Box::new(
            List::new().rows(
                ids.into_iter()
                    .map(|id| self.mail_row(id, theme).height(row_height)),
            ),
        )
    }
}
fn empty_message_list(label: &str, theme: &Theme) -> Box<dyn View> {
    Box::new(Padding::all(theme.spacing.large).content(Text::body(label).tone(TextTone::Secondary)))
}
impl View for Contents {
    fn measure(&self, c: Constraints, ctx: &mut MeasureContext<'_>) -> Size {
        match self.kind {
            Content::Folders => self.folders(c.maximum.width, ctx.theme).measure(c, ctx),
            Content::Reader => self.reader(c.maximum.width, ctx.theme).measure(c, ctx),
            Content::List => self
                .messages(ctx.theme, MailboxMetrics::measure(ctx).message_row_height)
                .measure(c, ctx),
        }
    }
    fn paint(&self, b: Rect, c: &mut PaintContext<'_>) {
        match self.kind {
            Content::Folders => self.folders(b.size.width, c.theme).paint(b, c),
            Content::Reader => self.reader(b.size.width, c.theme).paint(b, c),
            Content::List => {
                let metrics =
                    MailboxMetrics::new(c.theme, c.typography, c.text_measurer.font_scale());
                self.messages(c.theme, metrics.message_row_height)
                    .paint(b, c)
            }
        }
    }
    fn handle_event(&self, b: Rect, event: &ViewEvent, c: &mut EventContext<'_>) -> EventResult {
        match self.kind {
            Content::Folders => self
                .folders(b.size.width, c.theme())
                .handle_event(b, event, c),
            Content::Reader => self
                .reader(b.size.width, c.theme())
                .handle_event(b, event, c),
            Content::List => {
                let metrics = MailboxMetrics::measure(&c.measure_context());
                self.messages(c.theme(), metrics.message_row_height)
                    .handle_event(b, event, c)
            }
        }
    }
}
fn single(
    value: &str,
    role: TextRole,
    b: Rect,
    c: &mut PaintContext<'_>,
    color: Color,
    bold: bool,
) {
    Text::styled(value, role)
        .weight(if bold { 600 } else { 400 })
        .color(color)
        .single_line(true)
        .paint(b, c);
}

struct Glyph(SymbolName);
impl View for Glyph {
    fn measure(&self, c: Constraints, ctx: &mut MeasureContext<'_>) -> Size {
        let n = ctx.theme.layout.compact_icon_size;
        c.constrain(Size::new(n, n))
    }
    fn paint(&self, b: Rect, c: &mut PaintContext<'_>) {
        Icon::new(self.0)
            .size(c.theme.layout.compact_icon_size)
            .color(c.theme.colors.text_secondary)
            .paint(b, c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use appcore::viewkit::draw_command::DisplayList;
    use appcore::viewkit::platform::KeyModifiers;
    use appcore::viewkit::typography::TextMeasurer;
    struct Fixture {
        view: MailView,
        bounds: Cell<Rect>,
    }
    impl Fixture {
        fn new(width: f32) -> Self {
            Self {
                view: MailView::with_model(Model::sample(), false, Language::English),
                bounds: Cell::new(Rect::new(0.0, 0.0, width, 640.0)),
            }
        }
        fn event(&self, event: ViewEvent) -> Option<ContextMenuRequest> {
            let theme = Theme::current();
            let mut measurer = TextMeasurer::new();
            let mut ctx = EventContext::new(&theme, &theme.typography, &mut measurer);
            self.view.handle_event(self.bounds.get(), &event, &mut ctx);
            ctx.take_context_menu_request()
        }
        fn paint(&self) {
            let theme = Theme::current();
            let mut measurer = TextMeasurer::new();
            let mut list = DisplayList::new();
            self.view.paint(
                self.bounds.get(),
                &mut PaintContext::new(&mut list, &theme, &theme.typography, &mut measurer),
            );
            assert!(!list.commands().is_empty());
        }
        fn click(&self, p: Point) -> Option<ContextMenuRequest> {
            self.paint();
            self.event(ViewEvent::PointerPressed {
                position: p,
                button: PointerButton::Primary,
            });
            self.event(ViewEvent::PointerReleased {
                position: p,
                button: PointerButton::Primary,
            })
        }
        fn click_toolbar(&self, action: Action) -> Option<ContextMenuRequest> {
            let layout = self.view.core.layout(self.bounds.get());
            let (_, frame, _) = self
                .view
                .toolbar_items(&layout)
                .into_iter()
                .find(|(a, _, _)| *a == action)
                .expect("toolbar action");
            self.click(Point::new(
                frame.origin.x + frame.size.width / 2.0,
                frame.origin.y + frame.size.height / 2.0,
            ))
        }
        fn resize(&self, width: f32) {
            self.bounds.set(Rect::new(0.0, 0.0, width, 640.0));
            self.paint();
        }
    }
    #[test]
    fn message_selection_uses_viewkits_active_and_inactive_foreground() {
        for theme in [Theme::LIGHT, Theme::DARK] {
            for active in [true, false] {
                let f = Fixture::new(1080.0);
                let id = f.view.core.model.borrow().selected.unwrap();
                let sender = f
                    .view
                    .core
                    .model
                    .borrow()
                    .thread(id)
                    .unwrap()
                    .messages
                    .last()
                    .unwrap()
                    .sender
                    .clone();
                let contents = Contents {
                    core: f.view.core.clone(),
                    kind: Content::List,
                };
                let mut commands = DisplayList::new();
                let mut text = TextMeasurer::new();
                let mut context =
                    PaintContext::new(&mut commands, &theme, &theme.typography, &mut text)
                        .with_window_active(active);
                contents
                    .mail_row(id, &theme)
                    .paint(rect(0.0, 0.0, 320.0, MESSAGE_ROW_HEIGHT), &mut context);
                let expected = if active {
                    theme.list.selected_foreground
                } else {
                    theme.list.inactive_selected_foreground
                };
                assert!(commands.commands().iter().any(|command| matches!(command,
                    DrawCommand::DrawText { command } if command.text == sender && command.color == expected)));
            }
        }
    }
    #[test]
    fn mail_panes_share_one_continuous_clip_without_an_outline_border() {
        let f = Fixture::new(1080.0);
        let bounds = f.bounds.get();
        let pane = mail_pane_bounds(&f.view.core.layout(bounds)).unwrap();
        let theme = Theme::current();
        let mut text = TextMeasurer::new();
        let mut commands = DisplayList::new();
        f.view.paint(
            bounds,
            &mut PaintContext::new(&mut commands, &theme, &theme.typography, &mut text),
        );
        assert!(commands.commands().iter().any(|command| matches!(command,
            DrawCommand::FillRect { rect, color } if *rect == bounds && *color == theme.surface.sidebar_background)));
        assert!(commands.commands().iter().any(|command| matches!(command,
            DrawCommand::PushRoundedCornersClip { rect, radii } if *rect == pane && radii[0] == theme.radius.extra_large && radii[3] == theme.radius.extra_large)));
        assert!(!commands.commands().iter().any(|command| matches!(command,
            DrawCommand::StrokeInsideRoundedRect { rect, .. } if *rect == pane)));
    }

    #[test]
    fn composer_labels_align_with_sender_recipient_and_subject_text() {
        let f = Fixture::new(1080.0);
        with_accounts(&f);
        f.view.core.apply(Action::New, true);
        f.view.core.draft.to.set_value("recipient@example.test");
        f.view.core.draft.subject.set_value("Subject value");
        let sender = f
            .view
            .core
            .model
            .borrow()
            .account_label(f.view.core.sender.get())
            .to_owned();
        let theme = Theme::current();
        let mut text = TextMeasurer::new();
        let mut commands = DisplayList::new();
        f.view.paint(
            f.bounds.get(),
            &mut PaintContext::new(&mut commands, &theme, &theme.typography, &mut text),
        );
        for (label, value) in [
            ("From", sender.as_str()),
            ("To", "recipient@example.test"),
            ("Subject", "Subject value"),
        ] {
            let find = |value: &str| {
                commands
                    .commands()
                    .iter()
                    .find_map(|command| match command {
                        DrawCommand::DrawText { command } if command.text == value => Some(command),
                        _ => None,
                    })
                    .unwrap()
            };
            let label = find(label);
            let value = find(value);
            assert_eq!(label.bounds.origin.y, value.bounds.origin.y);
            assert_eq!(label.font_size, value.font_size);
            assert_eq!(label.line_height, value.line_height);
        }
    }
    #[test]
    fn toolbar_controls_stay_inside_the_header_and_never_overlap() {
        for width in [320.0, 400.0, 739.0, 740.0, 999.0, 1000.0, 1080.0, 1600.0] {
            for page in [Page::List, Page::Reader] {
                let f = Fixture::new(width);
                f.view.core.model.borrow_mut().page = page;
                let layout = f.view.core.layout(f.bounds.get());
                let toolbar = layout.toolbar();
                let items = f.view.toolbar_items(&layout);
                for (i, (_, frame, _)) in items.iter().enumerate() {
                    assert!(frame.origin.x >= toolbar.origin.x);
                    assert!(
                        frame.origin.x + frame.size.width <= toolbar.origin.x + toolbar.size.width
                    );
                    assert_eq!(
                        frame.origin.y + frame.size.height / 2.0,
                        toolbar.origin.y + toolbar.size.height / 2.0
                    );
                    assert!(frame.origin.y >= toolbar.origin.y);
                    assert!(
                        frame.origin.y + frame.size.height
                            <= toolbar.origin.y + toolbar.size.height
                    );
                    for (_, other, _) in &items[i + 1..] {
                        assert!(
                            frame.origin.x + frame.size.width <= other.origin.x
                                || other.origin.x + other.size.width <= frame.origin.x
                        );
                    }
                }
                f.paint();
            }
        }
    }
    #[test]
    fn scaled_mailbox_reflows_rows_search_and_status_with_matching_input_geometry() {
        for mut theme in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
            let scale = 24.0 / 13.0;
            for style in [
                &mut theme.typography.title_large,
                &mut theme.typography.title_small,
                &mut theme.typography.body,
                &mut theme.typography.label,
                &mut theme.typography.caption,
            ] {
                style.size *= scale;
                style.line_height *= scale;
            }
            let metrics = MailboxMetrics::new(&theme, &theme.typography, 1.0);
            assert!(metrics.message_row_height > MESSAGE_ROW_HEIGHT);
            assert!(metrics.status_height > STATUS_HEIGHT);
            for width in [360.0, 1080.0] {
                let f = Fixture::new(width);
                {
                    let mut model = f.view.core.model.borrow_mut();
                    model.page = Page::List;
                    let first = model.visible("")[0];
                    model
                        .threads
                        .iter_mut()
                        .find(|thread| thread.id == first)
                        .unwrap()
                        .subject = "来週のランチ".into();
                }
                *f.view.core.status.borrow_mut() = "Receiving mail…".into();
                let layout = f.view.core.mailbox_layout(f.bounds.get(), metrics);
                let search = layout.search().unwrap();
                let body = layout.list_body().unwrap();
                let (draw, _) = interface_frame(&f, &theme);
                let commands = draw.commands();
                let text = |value, left, right| {
                    commands
                        .iter()
                        .find_map(|command| match command {
                            DrawCommand::DrawText { command }
                                if command.text == value
                                    && command.bounds.origin.x >= left
                                    && command.bounds.origin.x < right =>
                            {
                                Some(command)
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| panic!("missing text {value:?} at window width {width}"))
                };
                let list_end = body.origin.x + body.size.width;
                let title = text("Inbox", body.origin.x, list_end);
                assert!(title.bounds.origin.y + title.line_height < search.origin.y);
                let status = text("Receiving mail…", 0.0, width);
                assert!(status.bounds.size.height >= status.line_height);
                assert!(search.origin.y + search.size.height < body.origin.y);

                let model = f.view.core.model.borrow();
                let visible = model.visible("");
                let first = model.thread(visible[0]).unwrap();
                let sender = text(
                    first.messages.last().unwrap().sender.as_str(),
                    body.origin.x,
                    list_end,
                );
                let subject = text(first.subject.as_str(), body.origin.x, list_end);
                assert!(sender.bounds.size.height >= sender.line_height);
                assert!(subject.bounds.size.height >= subject.line_height);
                assert!(sender.bounds.origin.y + sender.line_height <= subject.bounds.origin.y);
                drop(model);

                let mut fonts = TextMeasurer::new();
                let mut input = EventContext::new(&theme, &theme.typography, &mut fonts);
                let position = Point::new(
                    search.origin.x + 48.0,
                    search.origin.y + search.size.height * 0.5,
                );
                f.view.handle_event(
                    f.bounds.get(),
                    &ViewEvent::PointerPressed {
                        position,
                        button: PointerButton::Primary,
                    },
                    &mut input,
                );
                f.view.handle_event(
                    f.bounds.get(),
                    &ViewEvent::PointerReleased {
                        position,
                        button: PointerButton::Primary,
                    },
                    &mut input,
                );
                assert!(f.view.core.query.is_focused());
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn oversized_mail_rows_keep_unread_markers_and_dates_clear_of_the_scrollbar() {
        for (mut theme, language) in [
            (Theme::MATERIAL_LIGHT, Language::English),
            (Theme::MATERIAL_DARK, Language::Japanese),
        ] {
            let scale = 24.0 / 13.0;
            for style in [
                &mut theme.typography.title_large,
                &mut theme.typography.title_small,
                &mut theme.typography.body,
                &mut theme.typography.label,
                &mut theme.typography.caption,
            ] {
                style.size *= scale;
                style.line_height *= scale;
            }
            let f = Fixture {
                view: MailView::with_model(Model::preview(), true, language),
                bounds: Cell::new(Rect::new(0.0, 0.0, 1080.0, 720.0)),
            };
            let metrics = MailboxMetrics::new(&theme, &theme.typography, 1.0);
            let body = f.view.core.mailbox_layout(f.bounds.get(), metrics).list_body().unwrap();
            let right = body.origin.x + body.size.width;
            let (display, _) = interface_frame(&f, &theme);
            let scrollbar = display.commands().iter().find_map(|draw| match draw {
                DrawCommand::FillRoundedRect { rect, color, .. }
                    if *color == theme.scrollbar.thumb_color
                        && rect.origin.x > body.origin.x
                        && rect.origin.x < right
                        && rect.origin.y >= body.origin.y => Some(*rect),
                _ => None,
            }).expect("message scrollbar");
            for (row, date, unread) in [(0, "10:42", false), (1, "09:18", true), (2, "Yesterday", true)] {
                let top = body.origin.y + row as f32 * metrics.message_row_height;
                let in_row = |rect: Rect| {
                    rect.origin.x >= body.origin.x && rect.origin.x < right
                        && rect.origin.y >= top && rect.origin.y < top + metrics.message_row_height
                };
                let time = display.commands().iter().find_map(|draw| match draw {
                    DrawCommand::DrawText { command } if command.text == date
                        && in_row(command.bounds) => Some(command.bounds),
                    _ => None,
                }).unwrap_or_else(|| panic!("message row {row} lost its date {date}"));
                let time_end = time.origin.x + time.size.width;
                assert!(time_end < scrollbar.origin.x, "date {date} touches or crosses the scrollbar");
                let badge = display.commands().iter().find_map(|draw| match draw {
                    DrawCommand::FillRoundedRect { rect, color, .. }
                        if rect.size == Size::new(6., 6.) && *color == theme.colors.destructive
                           && in_row(*rect) => Some(*rect),
                    _ => None,
                });
                assert_eq!(badge.is_some(), unread, "unread state of row {row}");
                if let Some(badge) = badge {
                    assert!(time_end <= badge.origin.x, "date {date} overlaps its unread marker");
                    assert!(badge.origin.x + badge.size.width < scrollbar.origin.x,
                        "unread marker for {date} touches or crosses the scrollbar");
                }
            }
        }
    }

    #[test]
    fn status_changes_never_move_the_mail_panes_or_search_field() {
        let f = Fixture::new(1080.0);
        f.view.core.status.borrow_mut().clear();
        let before = f.view.core.layout(f.bounds.get());
        *f.view.core.status.borrow_mut() = "Receiving mail…".into();
        let after = f.view.core.layout(f.bounds.get());
        assert_eq!(before.list, after.list);
        assert_eq!(before.reader, after.reader);
        assert_eq!(before.search(), after.search());
        let list = after.list.unwrap();
        let search = after.search().unwrap();
        assert!(search.origin.x >= list.origin.x);
        assert!(search.origin.x + search.size.width <= list.origin.x + list.size.width);
        assert!(search.origin.y + search.size.height < after.list_body().unwrap().origin.y);
        f.paint();
    }
    #[test]
    fn desktop_compose_and_reader_actions_use_the_visible_toolbar_frames() {
        let f = Fixture::new(1080.0);
        let selected = f.view.core.model.borrow().selected;
        f.click_toolbar(Action::New);
        assert_eq!(f.view.core.model.borrow().page, Page::Compose);
        f.event(ViewEvent::KeyPressed {
            key: Key::Escape,
            modifiers: KeyModifiers::default(),
        });
        assert_eq!(f.view.core.model.borrow().selected, selected);
        f.click_toolbar(Action::Reply);
        assert_eq!(f.view.core.model.borrow().page, Page::Compose);
        assert_eq!(f.view.core.draft.to.value(), "haruka@example.test");
        f.event(ViewEvent::KeyPressed {
            key: Key::Escape,
            modifiers: KeyModifiers::default(),
        });
        let menu = f.click_toolbar(Action::Details).unwrap();
        let layout = f.view.core.layout(f.bounds.get());
        assert!(menu.position.y <= layout.list.unwrap().origin.y);
        f.click_toolbar(Action::Delete);
        assert_eq!(
            f.view
                .core
                .model
                .borrow()
                .thread(selected.unwrap())
                .unwrap()
                .folder,
            Folder::Trash
        );
    }
    #[test]
    fn compact_reader_back_and_window_resizing_preserve_selection_and_scroll() {
        let f = Fixture::new(400.0);
        let scroll = f.view.core.scroll(Content::List).state().clone();
        scroll.set_offset(0.0, 120.0);
        f.paint();
        f.click(Point::new(150.0, 274.0));
        assert_eq!(f.view.core.model.borrow().selected, Some(3));
        assert_eq!(f.view.core.model.borrow().page, Page::Reader);
        f.resize(1080.0);
        assert_eq!(f.view.core.model.borrow().selected, Some(3));
        f.resize(400.0);
        f.click_toolbar(Action::Back);
        assert_eq!(f.view.core.model.borrow().page, Page::List);
        f.paint();
        assert_eq!(scroll.offset_y(), 120.0);
    }
    #[test]
    fn folder_drawer_blocks_the_underlying_mail_list_and_compose_wins_over_rows() {
        let f = Fixture::new(400.0);
        f.click_toolbar(Action::Folders);
        assert!(f.view.core.model.borrow().folders_open);
        let selected = f.view.core.model.borrow().selected;
        f.click(Point::new(390.0, 300.0));
        assert!(!f.view.core.model.borrow().folders_open);
        assert_eq!(f.view.core.model.borrow().selected, selected);
        let fab = f
            .view
            .core
            .layout(f.bounds.get())
            .floating_compose()
            .unwrap();
        f.click(Point::new(fab.origin.x + 50.0, fab.origin.y + 20.0));
        assert_eq!(f.view.core.model.borrow().page, Page::Compose);
        assert_eq!(f.view.core.model.borrow().selected, selected);
    }
    #[test]
    fn search_uses_native_input_and_account_changes_do_not_show_other_account_mail() {
        let f = Fixture::new(1080.0);
        f.event(ViewEvent::KeyPressed {
            key: Key::Character('f'),
            modifiers: KeyModifiers::from_bits(KeyModifiers::CONTROL),
        });
        f.event(ViewEvent::TextInput {
            text: "リリース".into(),
        });
        assert_eq!(f.view.core.ids(), vec![2]);
        assert_eq!(f.view.core.model.borrow().selected, None);
        f.paint();
        f.view.core.apply(
            Action::Box(Mailbox {
                account: Some(1),
                folder: Folder::Inbox,
            }),
            true,
        );
        assert!(f.view.core.model.borrow().selected.is_none());
    }
    #[test]
    fn close_protects_live_and_background_drafts_but_ignores_empty_ones() {
        let f = Fixture::new(400.0);
        assert!(f.view.request_close());
        let core = &f.view.core;
        core.begin_draft(String::new(), String::new(), String::new());
        assert!(f.view.request_close());
        core.draft.body.set_value("まだ送信していません");
        assert!(!f.view.request_close());
        assert!(core.confirming_close.get());
        assert!(!f.view.request_close());
        core.confirming_close.set(false);
        core.begin_draft(String::new(), String::new(), String::new());
        assert!(!f.view.request_close());
        assert_eq!(core.drafts.borrow().len(), 2);
    }

    #[test]
    fn close_waits_for_delivery_and_does_not_offer_discard_while_sending() {
        let f = Fixture::new(400.0);
        f.view.core.sending.set(true);
        assert!(!f.view.request_close());
        assert!(!f.view.core.confirming_close.get());
        f.view.core.sending.set(false);
        assert!(f.view.request_close());
    }

    #[test]
    fn independent_in_session_drafts_survive_navigation_and_resizing() {
        let f = Fixture::new(400.0);
        f.view.core.apply(Action::New, false);
        f.paint();
        let fields = ComposeFrames::new(f.bounds.get());
        f.click(Point::new(
            fields.to.origin.x + 16.0,
            fields.to.origin.y + 16.0,
        ));
        f.event(ViewEvent::TextInput {
            text: "friend@example.test".into(),
        });
        f.click(Point::new(
            fields.subject.origin.x + 16.0,
            fields.subject.origin.y + 16.0,
        ));
        f.event(ViewEvent::TextInput {
            text: "こんにちは".into(),
        });
        f.click(Point::new(
            fields.body.origin.x + 16.0,
            fields.body.origin.y + 16.0,
        ));
        f.event(ViewEvent::TextInput {
            text: "あとで続きを書きます。".into(),
        });
        f.resize(1080.0);
        f.resize(400.0);
        assert_eq!(f.view.core.draft.body.value(), "あとで続きを書きます。");
        f.event(ViewEvent::KeyPressed {
            key: Key::Escape,
            modifiers: KeyModifiers::default(),
        });
        assert_eq!(f.view.core.drafts.borrow().len(), 1);
        f.view.core.apply(Action::Reply, false);
        assert_eq!(f.view.core.drafts.borrow().len(), 2);
        assert_eq!(f.view.core.draft.to.value(), "haruka@example.test");
        f.view.core.apply(Action::SaveDraft, false);
        f.view.core.apply(Action::ResumeDraft(1), false);
        assert_eq!(f.view.core.draft.subject.value(), "こんにちは");
        assert_eq!(f.view.core.draft.body.value(), "あとで続きを書きます。");
    }
    #[test]
    fn organization_uses_native_context_menu_and_moves_only_the_selected_sample() {
        let f = Fixture::new(1080.0);
        let menu = f.click_toolbar(Action::Details).unwrap();
        assert_eq!(menu.items.len(), 3);
        f.event(ViewEvent::ContextMenuResult {
            request_id: menu.request_id,
            command_id: Some(2),
        });
        assert!(f.view.core.model.borrow().thread(1).unwrap().flagged);
        f.view.core.apply(Action::Archive, true);
        assert_eq!(
            f.view.core.model.borrow().thread(1).unwrap().folder,
            Folder::Archive
        );
        assert_eq!(
            f.view.core.model.borrow().thread(2).unwrap().folder,
            Folder::Inbox
        );
        f.view.core.apply(
            Action::Box(Mailbox {
                account: None,
                folder: Folder::Archive,
            }),
            true,
        );
        f.paint();
        assert_eq!(f.view.core.ids(), vec![1]);
    }
    #[test]
    fn drawer_has_native_focus_scope_and_new_draft_shortcut_can_close_again() {
        let f = Fixture::new(400.0);
        f.view.core.apply(Action::Folders, false);
        let theme = Theme::current();
        let mut measurer = TextMeasurer::new();
        let mut list = DisplayList::new();
        let mut nodes = vec![];
        f.view.paint(
            f.bounds.get(),
            &mut PaintContext::new(&mut list, &theme, &theme.typography, &mut measurer)
                .with_accessibility_nodes(&mut nodes),
        );
        let scope = nodes.iter().position(|n| n.focus_scope).unwrap();
        assert!(nodes[scope + 1..].iter().any(|n| n.focusable));
        f.view.core.apply(Action::CloseFolders, false);
        f.view.core.apply(Action::New, false);
        f.event(ViewEvent::KeyPressed {
            key: Key::Character('n'),
            modifiers: KeyModifiers::from_bits(KeyModifiers::CONTROL),
        });
        f.event(ViewEvent::KeyPressed {
            key: Key::Escape,
            modifiers: KeyModifiers::default(),
        });
        assert_eq!(f.view.core.model.borrow().page, Page::List);
    }
    #[test]
    fn split_drag_keeps_the_reader_readable() {
        let f = Fixture::new(1080.0);
        f.paint();
        let l = f.view.core.layout(f.bounds.get());
        let list = l.list.unwrap();
        let x = list.origin.x + list.size.width;
        f.event(ViewEvent::PointerPressed {
            position: Point::new(x, 300.0),
            button: PointerButton::Primary,
        });
        f.event(ViewEvent::PointerMoved {
            position: Point::new(1000.0, 300.0),
        });
        f.event(ViewEvent::PointerReleased {
            position: Point::new(1000.0, 300.0),
            button: PointerButton::Primary,
        });
        f.paint();
        assert!(
            f.view
                .core
                .layout(f.bounds.get())
                .reader
                .unwrap()
                .size
                .width
                >= 400.0
        );
    }
    fn with_accounts(f: &Fixture) {
        f.view.core.accounts_loaded.set(true);
        let mut cfg = crate::tests::config();
        let first = backend::Account {
            id: [1; 16],
            config: cfg.clone(),
        };
        cfg.email = "work@example.test".into();
        f.view.core.model.borrow_mut().accounts = vec![
            first,
            backend::Account {
                id: [2; 16],
                config: cfg,
            },
        ];
    }
    fn completion(f: &Fixture, result: Result<Reply>) {
        let (tx, rx) = mpsc::channel();
        tx.send(result).ok();
        *f.view.core.worker.borrow_mut() = Some(rx);
        f.view.core.poll();
    }
    #[test]
    fn account_page_is_native_scrollable_and_modal() {
        let f = Fixture::new(360.0);
        with_accounts(&f);
        f.view.core.apply(Action::Accounts, false);
        f.paint();
        f.event(ViewEvent::KeyPressed {
            key: Key::Character('n'),
            modifiers: KeyModifiers::from_bits(KeyModifiers::CONTROL),
        });
        assert_ne!(f.view.core.model.borrow().page, Page::Compose);
        f.view.core.form.preset(0);
        assert_eq!(f.view.core.form.protocol.get(), backend::Protocol::Imap);
        f.event(ViewEvent::KeyPressed {
            key: Key::Escape,
            modifiers: KeyModifiers::default(),
        });
        assert!(!f.view.core.form.open.get());
    }
    #[test]
    fn compose_geometry_keeps_headers_editor_and_footer_separate() {
        for width in [320.0, 360.0, 440.0, 760.0, 1080.0, 1600.0] {
            for height in [320.0, 400.0, 440.0, 720.0] {
                let b = rect(24.0, 12.0, width, height);
                let f = ComposeFrames::new(b);
                for r in [
                    f.close,
                    f.send,
                    f.from,
                    f.to,
                    f.recipient_hint,
                    f.subject,
                    f.body,
                    f.footer,
                ] {
                    assert!(
                        r.origin.x >= b.origin.x && r.origin.x + r.size.width <= b.origin.x + width
                    );
                    assert!(
                        r.origin.y >= b.origin.y
                            && r.origin.y + r.size.height <= b.origin.y + height
                    );
                }
                assert!(f.close.origin.x + f.close.size.width < f.send.origin.x);
                assert_eq!(
                    f.close.origin.y + f.close.size.height / 2.0,
                    f.send.origin.y + f.send.size.height / 2.0
                );
                assert!(f.from.origin.y + f.from.size.height < f.to.origin.y);
                assert!(
                    f.recipient_hint.origin.y + f.recipient_hint.size.height <= f.subject.origin.y
                );
                assert!(f.subject.origin.y + f.subject.size.height < f.body.origin.y);
                assert!(f.body.origin.y + f.body.size.height < f.footer.origin.y);
                assert!(f.body.size.height >= 80.0);
            }
        }
    }
    #[test]
    fn recipient_feedback_uses_the_sending_parser_and_does_not_start_invalid_jobs() {
        let f = Fixture::new(360.0);
        with_accounts(&f);
        f.view.core.apply(Action::New, false);
        let frames = ComposeFrames::new(f.bounds.get());
        f.click(Point::new(
            frames.to.origin.x + 16.0,
            frames.to.origin.y + 16.0,
        ));
        f.event(ViewEvent::TextInput {
            text: "first@example.test, second@example.test".into(),
        });
        assert_eq!(f.view.core.draft.recipient_hint(), "2 recipients");
        assert!(!f.view.core.draft.recipient_invalid());
        let id = f.view.core.active_draft.get().unwrap();
        assert_eq!(
            f.view.core.drafts.borrow()[&id].to,
            "first@example.test, second@example.test"
        );
        f.view
            .core
            .draft
            .to
            .set_value("first@example.test, invalid");
        f.click(Point::new(
            frames.subject.origin.x + 16.0,
            frames.subject.origin.y + 16.0,
        ));
        assert!(f.view.core.draft.recipient_invalid());
        assert_eq!(f.view.core.draft.recipient_hint(), "Check email addresses.");
        f.click(Point::new(
            frames.send.origin.x + 24.0,
            frames.send.origin.y + 16.0,
        ));
        assert!(f.view.core.worker.borrow().is_none());
        f.view
            .core
            .draft
            .to
            .set_value("first@example.test, second@example.test");
        assert!(!f.view.core.draft.recipient_invalid());
        assert_eq!(f.view.core.draft.recipient_hint(), "2 recipients");
    }
    #[test]
    fn save_and_close_preserves_the_current_draft_and_clears_stale_feedback_on_reopen() {
        let f = Fixture::new(1080.0);
        f.view.core.apply(Action::New, true);
        let frames = ComposeFrames::new(f.bounds.get());
        let id = f.view.core.active_draft.get().unwrap();
        f.view.core.draft.to.set_value("friend@example.test");
        f.view.core.draft.subject.set_value("A saved draft");
        f.view.core.draft.body.set_value("Unsent text");
        f.click(Point::new(
            frames.close.origin.x + 24.0,
            frames.close.origin.y + 16.0,
        ));
        assert_ne!(f.view.core.model.borrow().page, Page::Compose);
        assert_eq!(f.view.core.drafts.borrow()[&id].body, "Unsent text");
        assert_eq!(
            &*f.view.core.status.borrow(),
            "Draft saved for this session."
        );
        f.view.core.apply(Action::ResumeDraft(id), true);
        assert_eq!(f.view.core.draft.subject.value(), "A saved draft");
        assert!(f.view.core.status.borrow().is_empty());
        f.paint();
    }
    #[test]
    fn wide_composer_sender_menu_is_anchored_to_the_centered_from_field() {
        let f = Fixture::new(1600.0);
        with_accounts(&f);
        f.view.core.apply(Action::New, true);
        let from = ComposeFrames::new(f.bounds.get()).from;
        let request = f
            .click(Point::new(from.origin.x + 24.0, from.origin.y + 16.0))
            .unwrap();
        assert_eq!(
            request.position,
            Point::new(from.origin.x, from.origin.y + from.size.height)
        );
        assert_eq!(request.items.len(), 2);
    }
    #[test]
    fn saving_then_changing_the_default_sender_does_not_rewrite_a_closed_draft() {
        let f = Fixture::new(1080.0);
        with_accounts(&f);
        let core = &f.view.core;
        core.apply(Action::New, true);
        core.draft.body.set_value("personal");
        let id = core.active_draft.get().unwrap();
        core.apply(Action::SaveDraft, true);
        core.sender.set(1);
        core.apply(Action::ResumeDraft(id), true);
        assert_eq!(core.sender.get(), 0);
        assert_eq!(core.draft.body.value(), "personal");
    }

    #[test]
    fn draft_sender_and_reply_account_survive_switches() {
        let f = Fixture::new(1080.0);
        with_accounts(&f);
        f.view.core.apply(Action::New, true);
        f.view.core.draft.body.set_value("personal draft");
        let first = f.view.core.active_draft.get().unwrap();
        f.view.core.apply(Action::SaveDraft, true);
        f.view.core.apply(Action::Open(2), true);
        f.view.core.apply(Action::Reply, true);
        assert_eq!(f.view.core.sender.get(), 1);
        assert_eq!(f.view.core.drafts.borrow()[&first].sender, 0);
        f.view.core.apply(Action::ResumeDraft(first), true);
        assert_eq!(f.view.core.sender.get(), 0);
        assert_eq!(f.view.core.draft.body.value(), "personal draft");
    }
    #[test]
    fn uncertain_delivery_retains_draft_and_success_clears_only_sent_draft() {
        let f = Fixture::new(1080.0);
        with_accounts(&f);
        f.view.core.apply(Action::New, true);
        f.view.core.draft.to.set_value("you@example.test");
        f.view.core.draft.body.set_value("body");
        f.view.core.save_draft();
        let id = f.view.core.active_draft.get().unwrap();
        completion(&f, Err(Error::DeliveryUnknown));
        assert_eq!(f.view.core.model.borrow().page, Page::Compose);
        assert!(f.view.core.drafts.borrow().contains_key(&id));
        assert_eq!(f.view.core.draft.body.value(), "body");
        let draft = f.view.core.drafts.borrow()[&id].clone();
        completion(&f, Ok(Reply::Sent(0, draft)));
        assert!(!f.view.core.drafts.borrow().contains_key(&id));
        assert!(f.view.core.draft.body.value().is_empty());
        assert!(
            f.view
                .core
                .model
                .borrow()
                .threads
                .iter()
                .any(|t| t.folder == Folder::Sent && t.messages[0].body == "body")
        );
    }
    #[test]
    fn inflight_send_cannot_be_replaced_by_keyboard_navigation() {
        let f = Fixture::new(1080.0);
        with_accounts(&f);
        f.view.core.apply(Action::New, true);
        let (_tx, rx) = mpsc::channel();
        *f.view.core.worker.borrow_mut() = Some(rx);
        f.view.core.sending.set(true);
        let id = f.view.core.active_draft.get();
        for key in [Key::Escape, Key::Character('n')] {
            f.event(ViewEvent::KeyPressed {
                key,
                modifiers: KeyModifiers::from_bits(KeyModifiers::CONTROL),
            });
        }
        assert_eq!(f.view.core.active_draft.get(), id);
        assert_eq!(f.view.core.model.borrow().page, Page::Compose);
    }
    #[test]
    fn sender_menu_lists_accounts_and_updates_only_the_open_draft() {
        let f = Fixture::new(360.0);
        with_accounts(&f);
        f.view.core.apply(Action::New, false);
        let frame = ComposeFrames::new(f.bounds.get()).from;
        let request = f
            .click(Point::new(frame.origin.x + 24.0, frame.origin.y + 16.0))
            .unwrap();
        assert_eq!(request.items.len(), 2);
        assert!(request.items[0].checked);
        f.event(ViewEvent::ContextMenuResult {
            request_id: request.request_id,
            command_id: Some(2),
        });
        assert_eq!(f.view.core.sender.get(), 1);
        let request = f
            .click(Point::new(frame.origin.x + 24.0, frame.origin.y + 16.0))
            .unwrap();
        f.view.core.apply(Action::New, false);
        f.event(ViewEvent::ContextMenuResult {
            request_id: request.request_id,
            command_id: Some(1),
        });
        assert_eq!(f.view.core.sender.get(), 1);
    }
    #[test]
    fn account_navigation_separates_setup_details_and_removal() {
        for width in [320.0, 560.0, 1080.0] {
            let f = Fixture::new(width);
            with_accounts(&f);
            f.view.core.apply(Action::Accounts, false);
            assert!(f.view.core.form.page.get() == AccountPage::List);
            f.paint();
            f.view.core.apply(Action::ChooseProvider, false);
            f.paint();
            f.view.core.apply(Action::Preset(0), false);
            f.paint();
            assert!(f.view.core.form.page.get() == AccountPage::Details);
            f.view.core.apply(Action::Advanced, false);
            f.paint();
            f.view.core.apply(Action::AccountBack, false);
            assert!(f.view.core.form.page.get() == AccountPage::Choose);
            f.view.core.apply(Action::ManageAccount(1), false);
            f.paint();
            f.view.core.apply(Action::ConfirmRemove(1), false);
            f.paint();
            assert_eq!(f.view.core.model.borrow().accounts.len(), 2);
            f.view.core.apply(Action::AccountBack, false);
            assert!(f.view.core.form.page.get() == AccountPage::Manage(1));
        }
    }
    fn interface_frame(f: &Fixture, theme: &Theme) -> (DisplayList, Vec<AccessibilityNode>) {
        let mut text = TextMeasurer::new();
        let mut display = DisplayList::new();
        let mut nodes = Vec::new();
        f.view.paint(
            f.bounds.get(),
            &mut PaintContext::new(&mut display, theme, &theme.typography, &mut text)
                .with_viewport_bounds(f.bounds.get())
                .with_accessibility_nodes(&mut nodes),
        );
        (display, nodes)
    }

    #[test]
    fn welcome_and_account_setup_follow_the_interface_language() {
        for (language, title, action, setup, address, invalid) in [
            (
                Language::English,
                "Welcome to Mail",
                "Add Account…",
                "Add an Account",
                "Email address",
                "Enter a valid email address.",
            ),
            (
                Language::Japanese,
                "Mail へようこそ",
                "アカウントを追加…",
                "アカウントを追加",
                "メールアドレス",
                "有効なメールアドレスを入力してください。",
            ),
        ] {
            for mode in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
                for width in [320.0, 640.0, 1080.0] {
                    let f = Fixture {
                        view: MailView::with_model(Model::empty(), false, language),
                        bounds: Cell::new(Rect::new(0.0, 0.0, width, 440.0)),
                    };
                    let mut theme = mode;
                    for role in [
                        &mut theme.typography.title_small,
                        &mut theme.typography.body,
                        &mut theme.typography.label,
                        &mut theme.typography.caption,
                    ] {
                        role.size *= 1.75;
                        role.line_height *= 1.75;
                    }
                    let (draw, nodes) = interface_frame(&f, &theme);
                    let has_text = |display: &DisplayList, value: &str| {
                        display.commands().iter().any(|draw|
                        matches!(draw, DrawCommand::DrawText { command } if command.text == value))
                    };
                    assert!(has_text(&draw, title));
                    let button = nodes
                        .iter()
                        .find(|node| {
                            node.role == AccessibilityRole::Button
                                && node.label.as_deref() == Some(action)
                        })
                        .unwrap()
                        .bounds;
                    assert!(button.size.width > 0.0 && button.size.height > 0.0);
                    assert!(f.bounds.get().intersection(button) == Some(button));
                    let mut text = TextMeasurer::new();
                    let mut context = EventContext::new(&theme, &theme.typography, &mut text);
                    let position = Point::new(
                        button.origin.x + button.size.width * 0.5,
                        button.origin.y + button.size.height * 0.5,
                    );
                    for event in [
                        ViewEvent::PointerPressed {
                            position,
                            button: PointerButton::Primary,
                        },
                        ViewEvent::PointerReleased {
                            position,
                            button: PointerButton::Primary,
                        },
                    ] {
                        f.view.handle_event(f.bounds.get(), &event, &mut context);
                    }
                    assert!(f.view.core.form.page.get() == AccountPage::Choose);
                    let (draw, _) = interface_frame(&f, &theme);
                    assert!(has_text(&draw, setup));
                    f.view.core.form.preset(0);
                    let (draw, _) = interface_frame(&f, &theme);
                    assert!(has_text(&draw, address));
                    assert!(f.view.core.form.credential().is_err());
                    assert_eq!(f.view.core.form.feedback.borrow().as_str(), invalid);
                    assert!(f.view.core.worker.borrow().is_none());
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unread_badges_follow_message_state_and_describe_the_count_once() {
        for (language, annotated_inbox, inbox) in [
            (Language::English, "Inbox, 2 unread", "Inbox"),
            (Language::Japanese, "受信箱, 未読2件", "受信箱"),
        ] {
            let f = Fixture {
                view: MailView::with_model(Model::preview(), true, language),
                bounds: Cell::new(Rect::new(0.0, 0.0, 1080.0, 640.0)),
            };
            for theme in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
                let mut model = Model::preview();
                for (index, thread) in model.threads.iter_mut().enumerate() {
                    thread.unread = index < 2;
                    thread.folder = Folder::Inbox;
                }
                *f.view.core.model.borrow_mut() = model;
                let dots = |display: &DisplayList| {
                    display.commands().iter().filter(|command| matches!(command,
                        DrawCommand::FillRoundedRect { rect, color, .. }
                            if rect.size == Size::new(6.0, 6.0) && *color == theme.colors.destructive,
                    )).count()
                };
                let (display, nodes) = interface_frame(&f, &theme);
                assert_eq!(dots(&display), 2);
                let row = nodes.iter().find(|node|
                    node.label.as_deref() == Some(annotated_inbox) && node.focusable
                ).expect("Inbox button names its unread count");
                assert!(f.bounds.get().intersection(row.bounds) == Some(row.bounds));
                let (_, description) = annotated_inbox.split_once(", ").unwrap();
                assert!(!nodes.iter().any(|node| node.role == AccessibilityRole::Status
                    && node.label.as_deref() == Some(description)));
                for thread in &mut f.view.core.model.borrow_mut().threads {
                    thread.unread = false;
                }
                let (display, nodes) = interface_frame(&f, &theme);
                assert_eq!(dots(&display), 0);
                assert!(nodes.iter().any(|node| node.label.as_deref() == Some(inbox) && node.focusable));
                assert!(!nodes.iter().any(|node| node.label.as_deref() == Some(annotated_inbox)));
            }
        }
    }

    #[test]
    fn empty_mailbox_has_a_direct_add_account_action() {
        let f = Fixture::new(360.0);
        *f.view.core.model.borrow_mut() = Model::empty();
        f.view.core.accounts_loaded.set(true);
        let theme = Theme::MATERIAL_LIGHT;
        let (_, nodes) = interface_frame(&f, &theme);
        let button = nodes
            .iter()
            .find(|node| {
                node.role == AccessibilityRole::Button
                    && node.label.as_deref() == Some("Add Account…")
            })
            .unwrap()
            .bounds;
        f.click(Point::new(
            button.origin.x + button.size.width * 0.5,
            button.origin.y + button.size.height * 0.5,
        ));
        assert!(f.view.core.form.open.get());
        assert!(f.view.core.form.page.get() == AccountPage::Choose);
    }
    #[test]
    fn symbols_remain_compact_in_an_oversized_allocation() {
        let theme = Theme::current();
        let mut measurer = TextMeasurer::new();
        let mut list = DisplayList::new();
        Glyph(SymbolName::Mail).paint(
            Rect::new(10.0, 20.0, 300.0, 180.0),
            &mut PaintContext::new(&mut list, &theme, &theme.typography, &mut measurer),
        );
        let shapes: Vec<_> = list
            .commands()
            .iter()
            .filter_map(|c| match c {
                DrawCommand::DrawSvg { command } => Some(command.bounds),
                _ => None,
            })
            .collect();
        assert!(!shapes.is_empty());
        for r in shapes {
            assert!(
                r.size.width <= theme.layout.compact_icon_size * 2.0
                    && r.size.height <= theme.layout.compact_icon_size * 2.0
            );
        }
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_preview_opens_mail_without_keychain_or_account_login() {
        let f = Fixture {
            view: MailView::with_model(Model::preview(), true, Language::English),
            bounds: Cell::new(Rect::new(0.0, 0.0, 360.0, 640.0)),
        };
        assert!(!f.view.needs_account());
        assert!(f.view.core.worker.borrow().is_none());
        f.paint();
        f.view.core.apply(Action::Refresh, false);
        assert!(f.view.core.worker.borrow().is_none());
        f.view.core.apply(Action::Open(2), false);
        f.paint();
        f.view.core.apply(Action::Reply, false);
        assert_eq!(f.view.core.draft.to.value(), "morgan@work.example.test");
        assert_eq!(f.view.core.sender.get(), 1);
        f.paint();
        f.view.core.apply(Action::Send, false);
        assert!(f.view.core.worker.borrow().is_none());
        f.view.core.start(Job::Load);
        assert!(f.view.core.worker.borrow().is_none());
        f.view.core.apply(Action::Accounts, false);
        assert!(f.view.core.form.page.get() == AccountPage::Choose);
        f.paint();
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn preview_samples_are_disposable_and_keep_real_mail_addresses_out() {
        let model = Model::preview();
        assert!(!model.threads.is_empty());
        assert!(
            model
                .accounts
                .iter()
                .all(|a| a.config.email.ends_with(".test"))
        );
        assert!(
            model
                .threads
                .iter()
                .flat_map(|t| t.messages.iter())
                .all(|m| m.address.ends_with(".test"))
        );
        let mut changed = Model::preview();
        changed.threads.clear();
        assert!(!Model::preview().threads.is_empty());
    }
    fn remote_fixture() -> Fixture {
        let f = Fixture::new(1080.0);
        with_accounts(&f);
        {
            let mut m = f.view.core.model.borrow_mut();
            m.threads.truncate(2);
            for t in &mut m.threads {
                t.unread = true;
            }
            m.remote_ids.insert((0, "imap:42:7".into()), 1);
            m.remote_ids.insert((1, "imap:42:8".into()), 2);
        }
        f
    }
    fn hold_network(f: &Fixture) -> mpsc::Sender<Result<Reply>> {
        let (tx, rx) = mpsc::channel();
        *f.view.core.worker.borrow_mut() = Some(rx);
        tx
    }
    #[test]
    fn opening_remote_messages_queues_each_identity_and_waits_for_confirmation() {
        let f = remote_fixture();
        let _hold = hold_network(&f);
        f.view.core.apply(Action::Open(1), true);
        f.view.core.apply(Action::Open(2), true);
        assert!(f.view.core.model.borrow().thread(1).unwrap().unread);
        assert!(f.view.core.model.borrow().thread(2).unwrap().unread);
        let first = f.view.core.take_next_flag().unwrap();
        let second = f.view.core.take_next_flag().unwrap();
        assert!(f.view.core.take_next_flag().is_none());
        assert_eq!(first.account.id, [1; 16]);
        assert_eq!(first.message.uid, 7);
        assert_eq!(second.account.id, [2; 16]);
        assert_eq!(second.message.uid, 8);
        *f.view.core.active_flag.borrow_mut() = Some(first.clone());
        completion(&f, Ok(Reply::FlagChanged(first)));
        assert!(!f.view.core.model.borrow().thread(1).unwrap().unread);
        assert!(f.view.core.model.borrow().thread(2).unwrap().unread);
        assert_eq!(f.view.core.model.borrow().selected, Some(2));
        *f.view.core.active_flag.borrow_mut() = Some(second.clone());
        completion(&f, Ok(Reply::FlagChanged(second)));
        assert!(!f.view.core.model.borrow().thread(2).unwrap().unread);
    }
    #[test]
    fn failed_read_update_keeps_confirmed_state_and_manual_retry_can_mark_unread() {
        let f = remote_fixture();
        let _hold = hold_network(&f);
        f.view.core.apply(Action::Open(1), true);
        f.paint();
        let menu = f.click_toolbar(Action::Details).unwrap();
        assert!(
            !menu
                .items
                .iter()
                .find(|i| i.command_id == 3)
                .unwrap()
                .enabled
        );
        let change = f.view.core.take_next_flag().unwrap();
        *f.view.core.active_flag.borrow_mut() = Some(change.clone());
        completion(&f, Err(Error::ReadStatusUnknown));
        assert!(f.view.core.model.borrow().thread(1).unwrap().unread);
        assert!(f.view.core.active_flag.borrow().is_none());
        assert!(
            f.view
                .core
                .status
                .borrow()
                .contains("could not be confirmed")
        );
        let _hold2 = hold_network(&f);
        f.view.core.apply(Action::Unread, true);
        let retry = f.view.core.take_next_flag().unwrap();
        assert!(retry.enabled);
        *f.view.core.active_flag.borrow_mut() = Some(retry.clone());
        completion(&f, Ok(Reply::FlagChanged(retry)));
        assert!(!f.view.core.model.borrow().thread(1).unwrap().unread);
        let _hold3 = hold_network(&f);
        f.view.core.apply(Action::Unread, true);
        let unread = f.view.core.take_next_flag().unwrap();
        assert!(!unread.enabled);
        *f.view.core.active_flag.borrow_mut() = Some(unread.clone());
        completion(&f, Ok(Reply::FlagChanged(unread)));
        assert!(f.view.core.model.borrow().thread(1).unwrap().unread);
    }
    #[test]
    fn stale_flag_queue_is_discarded_and_late_ack_cannot_change_a_replaced_message() {
        let f = remote_fixture();
        let _hold = hold_network(&f);
        f.view.core.apply(Action::Open(1), true);
        {
            let mut m = f.view.core.model.borrow_mut();
            m.remote_ids.remove(&(0, "imap:42:7".into()));
            m.remote_ids.insert((0, "imap:43:7".into()), 1);
        }
        assert!(f.view.core.take_next_flag().is_none());
        let account = f.view.core.model.borrow().accounts[0].clone();
        completion(
            &f,
            Ok(Reply::FlagChanged(FlagChange {
                account,
                message: crate::protocol::ImapMessageId {
                    validity: 42,
                    uid: 7,
                },
                flag: ImapFlag::Seen,
                enabled: true,
            })),
        );
        assert!(f.view.core.model.borrow().thread(1).unwrap().unread);
        assert!(!f.view.core.status.borrow().contains("updated"));
    }
    #[test]
    fn reply_editor_stays_editable_during_a_read_update() {
        let f = remote_fixture();
        let _hold = hold_network(&f);
        f.view.core.apply(Action::Open(1), true);
        f.view.core.apply(Action::Reply, true);
        f.paint();
        let body = ComposeFrames::new(f.bounds.get()).body;
        f.click(Point::new(body.origin.x + 20.0, body.origin.y + 16.0));
        f.event(ViewEvent::TextInput {
            text: "Still typing".into(),
        });
        assert_eq!(f.view.core.draft.body.value(), "Still typing");
        f.event(ViewEvent::KeyPressed {
            key: Key::Escape,
            modifiers: KeyModifiers::default(),
        });
        assert_ne!(f.view.core.model.borrow().page, Page::Compose);
    }
    #[test]
    fn queued_read_changes_coalesce_to_the_last_intent() {
        let f = remote_fixture();
        let account = f.view.core.model.borrow().accounts[0].clone();
        let message = crate::protocol::ImapMessageId {
            validity: 42,
            uid: 7,
        };
        for unread in [false, true, false] {
            f.view.core.queue_flag(FlagChange {
                account: account.clone(),
                message,
                flag: ImapFlag::Seen,
                enabled: !unread,
            });
        }
        assert_eq!(f.view.core.flag_queue.borrow().len(), 1);
        assert!(f.view.core.take_next_flag().unwrap().enabled);
    }
    #[test]
    fn seen_and_flagged_updates_on_one_message_are_independent() {
        let f = remote_fixture();
        let _hold = hold_network(&f);
        f.view.core.model.borrow_mut().threads[0].flagged = false;
        f.view.core.apply(Action::Open(1), true);
        f.view.core.apply(Action::Flag, true);
        assert_eq!(f.view.core.flag_queue.borrow().len(), 2);
        assert!(!f.view.core.model.borrow().thread(1).unwrap().flagged);
        assert!(f.view.core.model.borrow().thread(1).unwrap().unread);
        let seen = f.view.core.take_next_flag().unwrap();
        let flag = f.view.core.take_next_flag().unwrap();
        assert_eq!(seen.flag, ImapFlag::Seen);
        assert_eq!(flag.flag, ImapFlag::Flagged);
        *f.view.core.active_flag.borrow_mut() = Some(flag.clone());
        completion(&f, Ok(Reply::FlagChanged(flag)));
        assert!(f.view.core.model.borrow().thread(1).unwrap().flagged);
        assert!(f.view.core.model.borrow().thread(1).unwrap().unread);
        *f.view.core.active_flag.borrow_mut() = Some(seen.clone());
        completion(&f, Ok(Reply::FlagChanged(seen)));
        assert!(f.view.core.model.borrow().thread(1).unwrap().flagged);
        assert!(!f.view.core.model.borrow().thread(1).unwrap().unread);
    }
    #[test]
    fn failed_flag_update_preserves_confirmed_state_and_can_be_retried() {
        let f = remote_fixture();
        {
            let mut m = f.view.core.model.borrow_mut();
            m.threads[0].unread = false;
            m.threads[0].flagged = false;
        }
        let _hold = hold_network(&f);
        f.view.core.apply(Action::Open(1), true);
        f.view.core.apply(Action::Flag, true);
        f.paint();
        let menu = f.click_toolbar(Action::Details).unwrap();
        assert!(
            !menu
                .items
                .iter()
                .find(|i| i.command_id == 2)
                .unwrap()
                .enabled
        );
        assert!(
            menu.items
                .iter()
                .find(|i| i.command_id == 3)
                .unwrap()
                .enabled
        );
        let flag = f.view.core.take_next_flag().unwrap();
        *f.view.core.active_flag.borrow_mut() = Some(flag);
        completion(&f, Err(Error::FlagStatusUnknown));
        assert!(!f.view.core.model.borrow().thread(1).unwrap().flagged);
        assert!(
            f.view
                .core
                .status
                .borrow()
                .contains("Flag status could not be confirmed")
        );
        for enabled in [true, false] {
            let _hold = hold_network(&f);
            f.view.core.apply(Action::Flag, true);
            let flag = f.view.core.take_next_flag().unwrap();
            assert_eq!(flag.flag, ImapFlag::Flagged);
            assert_eq!(flag.enabled, enabled);
            *f.view.core.active_flag.borrow_mut() = Some(flag.clone());
            completion(&f, Ok(Reply::FlagChanged(flag)));
            assert_eq!(
                f.view.core.model.borrow().thread(1).unwrap().flagged,
                enabled
            );
            assert!(!f.view.core.model.borrow().thread(1).unwrap().unread);
        }
    }
    #[test]
    fn queue_coalesces_per_flag_and_opening_ignores_pending_flagged_intent() {
        let f = remote_fixture();
        let _hold = hold_network(&f);
        let account = f.view.core.model.borrow().accounts[0].clone();
        let message = crate::protocol::ImapMessageId {
            validity: 42,
            uid: 7,
        };
        f.view.core.queue_flag(FlagChange {
            account: account.clone(),
            message,
            flag: ImapFlag::Seen,
            enabled: true,
        });
        f.view.core.queue_flag(FlagChange {
            account: account.clone(),
            message,
            flag: ImapFlag::Flagged,
            enabled: true,
        });
        f.view.core.queue_flag(FlagChange {
            account: account.clone(),
            message,
            flag: ImapFlag::Seen,
            enabled: false,
        });
        assert_eq!(f.view.core.flag_queue.borrow().len(), 2);
        let first = f.view.core.take_next_flag().unwrap();
        let second = f.view.core.take_next_flag().unwrap();
        assert_eq!(first.flag, ImapFlag::Seen);
        assert!(!first.enabled);
        assert_eq!(second.flag, ImapFlag::Flagged);
        assert!(second.enabled);
        *f.view.core.active_flag.borrow_mut() = Some(second);
        f.view.core.apply(Action::Open(1), true);
        let opened = f.view.core.take_next_flag().unwrap();
        assert_eq!(opened.flag, ImapFlag::Seen);
        assert!(opened.enabled);
    }
    #[test]
    fn stale_flagged_ack_does_not_change_a_replacement_message() {
        let f = remote_fixture();
        let _hold = hold_network(&f);
        f.view.core.model.borrow_mut().selected = Some(1);
        f.view.core.apply(Action::Flag, true);
        let change = f.view.core.take_next_flag().unwrap();
        {
            let mut m = f.view.core.model.borrow_mut();
            m.remote_ids.remove(&(0, "imap:42:7".into()));
            m.remote_ids.insert((0, "imap:43:7".into()), 1);
        }
        *f.view.core.active_flag.borrow_mut() = Some(change.clone());
        completion(&f, Ok(Reply::FlagChanged(change)));
        assert!(!f.view.core.model.borrow().thread(1).unwrap().flagged);
        assert!(f.view.core.status.borrow().contains("mailbox changed"));
    }
    #[test]
    fn pop3_flagging_stays_local_and_does_not_create_a_worker() {
        let f = remote_fixture();
        {
            let mut m = f.view.core.model.borrow_mut();
            m.accounts[0].config.protocol = backend::Protocol::Pop3;
            m.selected = Some(1);
            m.threads[0].flagged = false;
        }
        f.view.core.apply(Action::Flag, true);
        assert!(f.view.core.model.borrow().thread(1).unwrap().flagged);
        assert!(f.view.core.worker.borrow().is_none());
        assert!(f.view.core.flag_queue.borrow().is_empty());
    }
}
