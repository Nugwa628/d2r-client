//! Account screens for the realm window (`d2r_ui::frontend::account`).
//!
//! - **Account Settings** opens from the sign-in screen. Change Password, Get New Password and Change Email each run
//!   on a short session of their own, like Create New Account: connect, version check, the request, close.
//!   - Change Password: SID_CHANGEPASSWORD, or SID_AUTH_ACCOUNTCHANGE / SID_AUTH_ACCOUNTCHANGEPROOF for an NLS
//!     server (`BncsSession::change_account_password`). Status 0 starts sign-in with the new password.
//!     PvPGN reports a successful change as 1, which this client treats as a refusal.
//!   - Get New Password sends SID_RESETPASSWORD without waiting for a reply. Dismissing
//!     `strAccountRecoverDone` returns to sign-in.
//!   - Change Email sends SID_CHANGEEMAIL and returns directly to sign-in.
//!   - Connection failures show `@strcantconnectserver`. The original password refusal text is unknown.
//! - **Email registration** runs between BNCS and realm logon when the server sends SID_SETEMAIL
//!   or NLS status 0x0E. The worker waits for the choice.
//!   - REGISTER sends SID_SETEMAIL with the address, disconnects and returns silently to sign-in.
//!   - Confirming DON'T REGISTER sends an empty address and continues sign-in.
//!   Off switch: `D2R_REALM_EMAIL=0` leaves the request unanswered, as before.
//! - Servers: PvPGN asks on a SID_LOGONRESPONSE2 logon of an account without an address (`client_init_email`).
//!   realmd never asks; it takes SID_RESETPASSWORD before a logon and ignores it, and SID_CHANGEEMAIL only after a
//!   logon (`allowedBeforeLogon`, open-source server code).

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use d2r_ui::assets::Assets;
use d2r_ui::frontend::account::{Account, AccountEvent, Form, Request};
use d2r_ui::frontend::login::Message;
use d2r_ui::frontend::text_input::TextKey;
use d2r_ui::ui::Ui;
use d2_bnet::session::{BncsSession, ClassicAuth, RealmError, RealmResult};

use super::{Cmd, Reply};

/// The worker's word to the sign-in screen about the address request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmailReply {
    /// the server asked: the address form opens
    Asked,
    /// REGISTER went out: the sign-in ends (module note)
    Registered,
}

fn email_on() -> bool {
    std::env::var("D2R_REALM_EMAIL").map_or(true, |v| v != "0")
}

/// The address request (module note). Ok(()): the sign-in goes on; Err: it ends
/// (REGISTER, a closed window or a lost connection). When `initial_email` is a valid address
/// collected before account creation, it is sent immediately without prompting a second time.
/// When `require_email` is true, an empty email (`Cmd::Email(None)`) is refused and never sent.
pub(super) fn email_request(
    bncs: &mut BncsSession,
    rx: &Receiver<Cmd>,
    tx: &Sender<Reply>,
    require_email: bool,
    initial_email: Option<&str>,
) -> RealmResult<()> {
    if !bncs.take_email_request() || (!require_email && initial_email.is_none() && !email_on()) {
        return Ok(());
    }
    if let Some(address) = initial_email.filter(|e| d2r_ui::frontend::account::valid_email(e)) {
        eprintln!("realm account: registering validated e-mail address from account creation (SID_SETEMAIL)");
        bncs.set_email(address)?;
        let _ = bncs.pump(Duration::from_millis(200));
        return Ok(());
    }
    eprintln!("realm account: the server asked for an e-mail address (SID_SETEMAIL)");
    let _ = tx.send(Reply::Email(EmailReply::Asked));
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Cmd::Email(Some(address))) => {
                bncs.set_email(&address)?;
                bncs.pump(Duration::from_millis(200))?;
                crate::realm_proof::finish_quic_bncs(bncs);
                let _ = tx.send(Reply::Email(EmailReply::Registered));
                return Err(RealmError::Closed);
            }
            Ok(Cmd::Email(None)) if require_email => {
                eprintln!("realm account: refused skipping e-mail registration (--require-email)");
            }
            Ok(Cmd::Email(None)) => {
                bncs.set_email("")?;
                return Ok(());
            }
            Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => return Err(RealmError::Closed),
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => bncs.pump(Duration::from_millis(10))?,
        }
    }
}

/// One Account Settings request on its own short session (module note): Ok with the answer box's text, or None
/// when the form closes without one.
pub(super) fn request(server: &str, classic: ClassicAuth, r: &Request) -> Result<Option<&'static str>, String> {
    let run = || -> Result<Option<&'static str>, RealmError> {
        let mut bncs = super::worker::connect_gateway(server, classic)?;
        let answer = match r {
            Request::ChangePassword { account, old_password, new_password } => {
                bncs.change_account_password(account, old_password, new_password)?;
                None
            }
            Request::GetNewPassword { account, email } => {
                bncs.reset_password(account, email)?;
                // no answer is expected (1.14d goes on at once): the short pump only lets the server read it, and a
                // server that closes the connection on it (realmd before a logon, `allowedBeforeLogon`) changes nothing
                let _ = bncs.pump(Duration::from_millis(200));
                Some("@strAccountRecoverDone")
            }
            Request::ChangeEmail { account, old_email, new_email } => {
                bncs.change_email(account, old_email, new_email)?;
                let _ = bncs.pump(Duration::from_millis(200)); // as SID_RESETPASSWORD above
                None
            }
            Request::CreateAccount { .. } | Request::Register(_) | Request::Skip => None,
        };
        crate::realm_proof::finish_quic_bncs(&mut bncs);
        Ok(answer)
    };
    run().map_err(|e| match e {
        RealmError::Io(_) | RealmError::Timeout { .. } | RealmError::Closed => "@strcantconnectserver".into(),
        other => super::worker::describe(&other),
    })
}

/// What a finished request asks the sign-in screen to do.
#[derive(PartialEq, Eq)]
pub(super) enum Then {
    /// nothing more
    Stay,
    /// sign in with this account and the new password (after Change Password)
    SignIn(String, String),
    /// account created with a validated e-mail address: return to sign-in with credentials prefilled
    Created { account: String, password: String, email: String },
}

impl std::fmt::Debug for Then {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Then::Stay => write!(f, "Stay"),
            Then::SignIn(account, _) => write!(f, "SignIn({account:?}, masked)"),
            Then::Created { account, email, .. } => write!(f, "Created {{ account: {account:?}, password: masked, email: {email:?} }}"),
        }
    }
}

enum PendingAction {
    None,
    SignIn(String, String),
    Created { account: String, password: String, email: String },
}

/// The sign-in screen's account part (one per [`super::login::LoginStage`]).
pub(super) struct AccountStage {
    pub(super) form: Account,
    pub(super) open: bool,
    /// enforce e-mail registration on `Form::BindEmail` (never send an empty `SID_SETEMAIL`)
    pub(super) require_email: bool,
    /// a request under way: its answer and follow-up action
    pending: Option<(Receiver<Result<Option<&'static str>, String>>, PendingAction)>,
    /// the worker's command channel while a sign-in runs (the address request's answer)
    pub(super) commands: Option<Sender<Cmd>>,
    /// REGISTER went out: the sign-in's end shows no error
    pub(super) registered: bool,
    /// BindEmail was aborted via Cancel/Escape: the sign-in ends cleanly without a connection error
    pub(super) cancelled_email: bool,
}

impl AccountStage {
    pub(super) fn new(assets: &Assets, require_email: bool) -> Result<Self, String> {
        Ok(Self {
            form: Account::new(assets, Form::Menu, "")?.with_require_email(require_email),
            open: false,
            require_email,
            pending: None,
            commands: None,
            registered: false,
            cancelled_email: false,
        })
    }

    /// No layout (tests without the game archives).
    #[cfg(test)]
    pub(super) fn empty() -> Self {
        Self {
            form: Account::empty(),
            open: false,
            require_email: false,
            pending: None,
            commands: None,
            registered: false,
            cancelled_email: false,
        }
    }

    #[cfg(test)]
    pub(super) fn set_require_email(&mut self, required: bool) {
        self.require_email = required;
        self.form.require_email = required;
    }

    /// Account Settings from the sign-in screen.
    pub(super) fn open_menu(&mut self, account: &str) {
        self.form.open(Form::Menu, account);
        self.form.busy = false;
        self.open = true;
    }

    /// Create Account from the sign-in screen, carrying over any typed account name and password.
    pub(super) fn open_create_account(&mut self, account: &str, password: &str) {
        self.form.open_create_account(account, password);
        self.form.busy = false;
        self.open = true;
    }

    pub(super) fn busy(&self) -> bool {
        self.open && self.form.busy
    }

    /// One form event: a request starts (on its own thread), or the form closes.
    pub(super) fn event(&mut self, e: AccountEvent, server: &str, classic: &ClassicAuth) {
        match e {
            AccountEvent::Close => {
                if self.form.form == Form::BindEmail {
                    self.cancelled_email = true;
                    if let Some(c) = self.commands.take() {
                        let _ = c.send(Cmd::Quit);
                    }
                    self.form.busy = false;
                }
                self.open = false;
            }
            AccountEvent::Submit(Request::Skip) if self.require_email => {
                self.form.message = Some(Message::Error(
                    "This realm requires registering an e-mail address.".into(),
                ));
            }
            AccountEvent::Submit(r @ (Request::Register(_) | Request::Skip)) => {
                let answer = match r {
                    Request::Register(a) => Some(a),
                    _ => None,
                };
                let skip = answer.is_none();
                if let Some(c) = &self.commands {
                    let _ = c.send(Cmd::Email(answer));
                }
                // skipped: the sign-in goes on behind the closed form; REGISTER waits for the worker's word
                self.form.busy = !skip;
                self.open = !skip;
            }
            AccountEvent::Submit(Request::CreateAccount { account, password, email }) => {
                // Validate locally before spawning a worker thread or opening any BNCS socket.
                if let Err(msg) = super::login::validate_create_account(&account, &password, &email) {
                    self.form.busy = false;
                    self.form.message = Some(Message::Error(msg));
                    return;
                }
                let action = PendingAction::Created {
                    account: account.clone(),
                    password: password.clone(),
                    email: email.clone(),
                };
                let (tx, rx) = mpsc::channel();
                let (server, classic) = (server.to_string(), classic.clone());
                self.form.busy = true;
                self.form.message = Some(Message::Info("@strConnecting".into()));
                let spawned = std::thread::Builder::new().name("lobby account create".into()).spawn(move || {
                    let _ = tx.send(super::login::create_account(&server, &account, password, &email, classic).map(|()| None));
                });
                match spawned {
                    Ok(_) => self.pending = Some((rx, action)),
                    Err(e) => {
                        self.form.busy = false;
                        self.form.message = Some(Message::Error(format!("The account creation could not start: {e}")));
                    }
                }
            }
            AccountEvent::Submit(r) => {
                let action = match &r {
                    Request::ChangePassword { account, new_password, .. } => PendingAction::SignIn(account.clone(), new_password.clone()),
                    _ => PendingAction::None,
                };
                let (tx, rx) = mpsc::channel();
                let (server, classic) = (server.to_string(), classic.clone());
                self.form.busy = true;
                self.form.message = Some(Message::Info("@strConnecting".into()));
                let spawned = std::thread::Builder::new().name("realm account".into()).spawn(move || {
                    let _ = tx.send(request(&server, classic, &r));
                });
                match spawned {
                    Ok(_) => self.pending = Some((rx, action)),
                    Err(e) => {
                        self.form.busy = false;
                        self.form.message = Some(Message::Error(format!("The request could not start: {e}")));
                    }
                }
            }
        }
    }

    /// A finished request: its answer box, or the form closes; a password change signs in.
    pub(super) fn poll(&mut self) -> Then {
        let Some((rx, _)) = &self.pending else { return Then::Stay };
        let answer = match rx.try_recv() {
            Ok(a) => a,
            Err(mpsc::TryRecvError::Empty) => return Then::Stay,
            Err(mpsc::TryRecvError::Disconnected) => Err("The request ended without an answer.".into()),
        };
        let (_, action) = self.pending.take().expect("pending is set");
        self.form.message = None;
        match answer {
            Ok(text) => {
                if self.form.answer(text) == Some(AccountEvent::Close) {
                    self.open = false;
                }
                match action {
                    PendingAction::SignIn(account, password) => {
                        self.open = false;
                        Then::SignIn(account, password)
                    }
                    PendingAction::Created { account, password, email } => {
                        self.open = false;
                        Then::Created { account, password, email }
                    }
                    PendingAction::None => Then::Stay,
                }
            }
            Err(e) => {
                self.form.busy = false;
                self.form.message = Some(Message::Error(e));
                Then::Stay
            }
        }
    }

    /// The worker's address request reply.
    pub(super) fn email_reply(&mut self, r: EmailReply) {
        match r {
            EmailReply::Asked => {
                self.form.open(Form::BindEmail, "");
                self.form.busy = false;
                self.open = true;
            }
            EmailReply::Registered => {
                self.registered = true;
                self.open = false;
            }
        }
    }

    /// Draws the open form; its events start requests (see [`AccountStage::event`]).
    pub(super) fn draw(&mut self, ui: &mut Ui<'_>, keys: &[TextKey], server: &str, classic: &ClassicAuth) {
        if let Some(e) = self.form.draw(ui, keys) {
            self.event(e, server, classic);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_change_signs_in_and_an_answer_box_waits() {
        // installed layouts only
        let assets = Assets::load(Box::new(d2r_ui::assets::GameReader::new().expect("the installed game files"))).expect("installed layouts");
        let mut s = AccountStage::new(&assets, false).expect("account stage");
        s.open_menu("acc");
        assert!(s.open && !s.busy());
        // a finished password change: the form closes and the sign-in starts with the new password
        let (tx, rx) = mpsc::channel();
        s.form.busy = true;
        s.pending = Some((rx, PendingAction::SignIn("acc".into(), "new1".into())));
        assert_eq!(s.poll(), Then::Stay);
        tx.send(Ok(None)).unwrap();
        assert_eq!(s.poll(), Then::SignIn("acc".into(), "new1".into()));
        assert!(!s.open);
        // Get New Password: the answer box stays until its OK
        s.open_menu("acc");
        s.form.open(Form::GetNewPassword, "acc");
        let (tx, rx) = mpsc::channel();
        s.pending = Some((rx, PendingAction::None));
        tx.send(Ok(Some("@strAccountRecoverDone"))).unwrap();
        assert_eq!(s.poll(), Then::Stay);
        assert!(s.open);
        assert_eq!(s.form.popup_prompt(), Some("@strAccountRecoverDone"));
        // a failure stays on the form with its text
        let (tx, rx) = mpsc::channel();
        s.pending = Some((rx, PendingAction::None));
        tx.send(Err("@strcantconnectserver".into())).unwrap();
        s.poll();
        assert_eq!(s.form.message, Some(Message::Error("@strcantconnectserver".into())));
        // the address request: Asked opens the form, REGISTER goes to the worker, Registered closes it
        let (cmd_tx, cmd_rx) = mpsc::channel();
        s.commands = Some(cmd_tx);
        s.email_reply(EmailReply::Asked);
        assert_eq!((s.open, s.form.form), (true, Form::BindEmail));
        s.event(AccountEvent::Submit(Request::Register("me@example.com".into())), "127.0.0.1:6112", &ClassicAuth::default());
        assert!(matches!(cmd_rx.try_recv(), Ok(Cmd::Email(Some(a))) if a == "me@example.com"));
        s.email_reply(EmailReply::Registered);
        assert!(s.registered && !s.open);
    }

    #[test]
    fn require_email_refuses_skip_and_allows_register_or_cancel() {
        let mut s = AccountStage::empty();
        s.set_require_email(true);
        let (cmd_tx, cmd_rx) = mpsc::channel();
        s.commands = Some(cmd_tx);
        s.email_reply(EmailReply::Asked);
        assert_eq!((s.open, s.form.form), (true, Form::BindEmail));

        // Even if a Request::Skip event arrives directly, it is refused and never sends Cmd::Email(None).
        s.event(AccountEvent::Submit(Request::Skip), "127.0.0.1:6112", &ClassicAuth::default());
        assert!(cmd_rx.try_recv().is_err(), "must never send empty SID_SETEMAIL when require_email is set");
        assert!(s.open && !s.form.busy);
        assert!(matches!(s.form.message, Some(Message::Error(_))));

        // Valid registration still sends Cmd::Email(Some(...)).
        s.event(
            AccountEvent::Submit(Request::Register("me@example.invalid".into())),
            "127.0.0.1:6112",
            &ClassicAuth::default(),
        );
        assert!(matches!(cmd_rx.try_recv(), Ok(Cmd::Email(Some(a))) if a == "me@example.invalid"));

        // Closing BindEmail sends Cmd::Quit so the worker aborts cleanly without sending empty SID_SETEMAIL.
        s.form.busy = false;
        s.event(AccountEvent::Close, "127.0.0.1:6112", &ClassicAuth::default());
        assert!(matches!(cmd_rx.try_recv(), Ok(Cmd::Quit)));
        assert!(!s.open && s.cancelled_email);
    }
}
