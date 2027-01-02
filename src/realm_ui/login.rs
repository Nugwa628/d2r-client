//! The realm window's Battle.net sign-in screen (lobby).
//!
//! `d2r-client realm` without `--credentials-stdin` opens on this screen (after the start-up logo movie, clientui).
//! The screen is `d2r_ui::frontend::login` (plain black, the Bestiary search box widget, no installed layout).
//! - **Log In** starts the realm worker ([`Worker::spawn`], realm's session owner) with the typed account and
//!   password. A refused or failed sign-in comes back as `Reply::Closed` before `Reply::Account`; the screen stays
//!   with the reason. `Reply::Account` ends the screen, and character select follows from MCP_CHARLIST2 as before.
//! - **Create Account** opens `d2r_ui::frontend::account::Form::CreateAccount` requiring Account Name, Password,
//!   and a validated Email Address before connecting. Once validated locally, a short BNCS session creates the
//!   account (SID_CREATEACCOUNT2 or SID_AUTH_ACCOUNTCREATE), logs on, and immediately sends SID_SETEMAIL with the
//!   validated non-empty e-mail address before closing. It does not stay signed in.
//! - **Save password**: after a successful sign-in the account name is stored in plain text and, when checked, the
//!   password encrypted with Windows DPAPI (`CryptProtectData`, current-user scope, UI forbidden), or on unix sealed
//!   to the Linux user and machine (`login_sealed_unix.rs`, `0600`), in the client's
//!   settings folder ([`SAVE_FILE`] under `d2r_options::file::settings_dir`). Unchecked, a saved password is
//!   removed. A password that cannot be saved never stops the account name from being saved. The password is never
//!   logged or printed.
//! - `--credentials-stdin` keeps the console launcher prompts.
//!
//! Answer texts: installed keys where the game has them, else English.
//! - SOURCE (public documentation, BNETDocs SID_CREATEACCOUNT2 0x3D): 1 too short, 2 invalid characters, 3 banned
//!   word, 4 exists (`@strcharfailedduetoname`), 5 still being created, 6 too few alphanumerics.
//! - realmd answers a taken name with
//!   code 1 (also its extension refusals). The screen refuses names under two characters itself
//!   (`@stratleasttwochars`, the installed string) and sends nothing, so a code 1 for a sent name shows the taken-name
//!   text. A code 1 for an extension refusal shows the same text (UNRESOLVED: realmd sends no reason).
//! - SOURCE (public documentation, BNETDocs SID_AUTH_ACCOUNTCREATE 0x52): 4 exists, 9 banned word, 0x0A too few
//!   alphanumerics, 0x0B adjacent punctuation, 0x0C too much punctuation.
//! - SID_CREATEACCOUNT2 codes 7 and 8 mean adjacent or excessive punctuation. SID_AUTH_ACCOUNTCREATE
//!   uses them for a short name or invalid character. Use `BncsSession::logon_type` to choose
//!   the reply type (0 for SID_CREATEACCOUNT2, otherwise NLS).
//! - SOURCE (public documentation, BNETDocs SID_LOGONRESPONSE2 0x3A and SID_AUTH_ACCOUNTLOGON / LOGONPROOF): 1 no
//!   such account (`@straccountdoesnotexist`), 2 wrong password (`@strwrongpassword`), 6 closed (with the server's
//!   reason).
//! - A connection failure shows `@strcantconnectserver`; the success of a creation has no key: "Account created."

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
#[cfg(test)]
use std::sync::Arc;

use d2r_ui::assets::Assets;
use d2r_ui::draw::{Rect, Tex};
use d2r_ui::frontend::brand::{FrontendBrand, Panel};
use d2r_ui::frontend::login::{self, Login, LoginEvent, Message};
use d2r_ui::frontend::modal::Modal;
use d2r_ui::frontend::text_input::TextKey;
use d2r_ui::frontend::tree::Tree;
use d2r_ui::text::{HAlign, VAlign};
use d2r_ui::ui::Ui;
use d2_bnet::bncs_server::{account_create as ac, logon};
use d2_bnet::session::{ClassicAuth, RealmError};

#[cfg(unix)]
#[path = "login_sealed_unix.rs"]
mod sealed;

use super::account::{AccountStage, Then};
use super::worker::CloseCause;
use super::{Frontend, Reply, Worker};

/// The saved sign-in, in the settings folder (module note).
pub const SAVE_FILE: &str = "realm-login1300.json";
/// DPAPI optional entropy: ties the blob to this use (a blob from another program does not decrypt here).
#[cfg(not(unix))]
const ENTROPY: &[u8] = b"d2rvs realm login1300";

/// Realm sign-in policies supplied by CLI flags and preserved across reconnect recovery.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct LoginPolicy {
    /// Enforce e-mail registration on `Form::BindEmail` (`--require-email`).
    pub(super) require_email: bool,
    /// Optional validated `https://` account registration page (`--registration-url`).
    pub(super) registration_url: Option<String>,
}

/// The sign-in screen's state between frames.
pub struct LoginStage {
    pub form: Login,
    tree: Tree,
    server: String,
    classic: ClassicAuth,
    policy: LoginPolicy,
    /// the account a sign-in is under way for
    signing_in: Option<String>,
    /// the worker a Log In started, for the host to take ([`take_worker`])
    worker: Option<Worker>,
    /// validated (account, email) from a Create Account pass, forwarded as fallback if logon asks for SID_SETEMAIL
    pending_email: Option<(String, String)>,
    /// a background browser launch under way: its answer
    opening_browser: Option<Receiver<Result<(), String>>>,
    /// optional test hook overriding system browser launch
    #[cfg(test)]
    browser_opener: Option<Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>>,
    /// the settings folder for [`SAVE_FILE`]; None: nothing is saved
    save_dir: Option<PathBuf>,
    /// the headless check's account and password (from the launcher pipe), typed in by `lobby_check`
    pub(super) script: Option<(String, String)>,
    /// Account Settings and the e-mail address request (`account`)
    pub(super) account: AccountStage,
    /// the realm line of a window opened from a preset, drawn under the form (not a `Message`)
    realm_label: Option<String>,
}

impl LoginStage {
    pub(super) fn new(assets: &Assets, server: &str, classic: ClassicAuth, save_dir: Option<PathBuf>, policy: LoginPolicy) -> Result<Self, String> {
        let saved = save_dir.as_deref().and_then(|d| load(d, server));
        let form = match &saved {
            Some(s) => Login::new(&s.account, s.password.as_deref()),
            None => Login::default(),
        };
        Self::with_form(assets, server, classic, save_dir, form, policy)
    }

    /// Build a sign-in after the realm session has ended. The account name is the only prefill.
    pub(super) fn recover(assets: &Assets, server: &str, classic: ClassicAuth, account: &str, reason: &str, policy: LoginPolicy) -> Result<Self, String> {
        let mut form = Login::new(account, None);
        form.message = Some(Message::Error(reason.into()));
        let save_dir = d2r_ui::options::store::file::settings_dir();
        Self::with_form(assets, server, classic, save_dir, form, policy)
    }

    fn with_form(assets: &Assets, server: &str, classic: ClassicAuth, save_dir: Option<PathBuf>, mut form: Login, policy: LoginPolicy) -> Result<Self, String> {
        form.has_registration_url = policy.registration_url.is_some();
        form = form.with_brand(super::login_brand::current());
        let account = AccountStage::new(assets, policy.require_email)?;
        Ok(Self {
            form,
            tree: login::layout(assets)?,
            server: server.into(),
            classic,
            policy,
            signing_in: None,
            worker: None,
            pending_email: None,
            opening_browser: None,
            #[cfg(test)]
            browser_opener: None,
            save_dir,
            script: None,
            account,
            realm_label: super::online_preset::realm_label_for_server(server),
        })
    }

    #[cfg(test)]
    pub(super) fn policy(&self) -> &LoginPolicy {
        &self.policy
    }

    #[cfg(test)]
    pub(super) fn set_browser_opener(&mut self, opener: impl Fn(&str) -> Result<(), String> + Send + Sync + 'static) {
        self.browser_opener = Some(Arc::new(opener));
    }

    /// One screen event (the window's or the check's).
    pub(super) fn event(&mut self, e: LoginEvent) -> bool {
        match e {
            LoginEvent::Quit => return true,
            LoginEvent::LogIn if self.form.can_submit() => {
                let account = self.form.account.text().to_string();
                let initial_email = self.pending_email.take().and_then(|(acc, email)| {
                    acc.eq_ignore_ascii_case(&account).then_some(email)
                });
                self.form.busy = true;
                self.form.message = Some(Message::Info("@strConnecting".into()));
                let worker = Worker::spawn_with_email(
                    self.server.clone(),
                    account.clone(),
                    self.form.take_password(),
                    false,
                    self.classic.clone(),
                    self.policy.require_email,
                    initial_email,
                );
                self.account.commands = Some(worker.commands.clone()); // The e-mail address request's answer
                self.account.registered = false;
                self.account.cancelled_email = false;
                self.worker = Some(worker);
                self.signing_in = Some(account);
            }
            LoginEvent::CreateAccount if !self.busy() => {
                self.account.open_create_account(self.form.account.text(), &self.form.take_password());
            }
            LoginEvent::AccountSettings => self.account.open_menu(self.form.account.text()),
            LoginEvent::RegisterInBrowser => {
                if self.opening_browser.is_some() {
                    return false;
                }
                let Some(url) = self.policy.registration_url.clone() else {
                    return false;
                };
                #[cfg(test)]
                if let Some(opener) = self.browser_opener.clone() {
                    self.form.message = Some(match opener(&url) {
                        Ok(()) => Message::Info("Opened registration page in browser.".into()),
                        Err(e) => Message::Error(e),
                    });
                    return false;
                }
                let (tx, rx) = mpsc::channel();
                self.form.message = Some(Message::Info("Opening registration page in browser...".into()));
                let spawned = std::thread::Builder::new().name("realm open browser".into()).spawn(move || {
                    let _ = tx.send(crate::open_url::open_https_url(&url));
                });
                match spawned {
                    Ok(_) => self.opening_browser = Some(rx),
                    Err(e) => {
                        self.form.message = Some(Message::Error(format!("Could not open browser: {e}")));
                    }
                }
            }
            LoginEvent::LogIn | LoginEvent::CreateAccount => {}
        }
        false
    }

    /// The browser launch answer, once ready.
    pub(super) fn poll(&mut self) {
        if let Some(rx) = &self.opening_browser {
            match rx.try_recv() {
                Ok(Ok(())) => {
                    self.opening_browser = None;
                    self.form.message = Some(Message::Info("Opened registration page in browser.".into()));
                }
                Ok(Err(e)) => {
                    self.opening_browser = None;
                    self.form.message = Some(Message::Error(e));
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.opening_browser = None;
                    self.form.message = Some(Message::Error("Could not open registration page in browser.".into()));
                }
            }
        }
    }

    /// True while a request is under way.
    pub(super) fn busy(&self) -> bool {
        self.form.busy || self.account.busy() // Account requests
    }

    pub(super) fn server(&self) -> &str {
        &self.server
    }

    /// Where a successful sign-in is saved (None: not saved).
    pub(super) fn save_dir(&self) -> Option<&Path> {
        self.save_dir.as_deref()
    }

    pub(super) fn draw(&mut self, ui: &mut Ui<'_>, keys: &[TextKey]) -> bool {
        self.poll();
        // An open account form draws instead of the sign-in form; a password change signs in
        if self.account_poll() {
            return false;
        }
        if self.account.open {
            let (server, classic) = (self.server.clone(), self.classic.clone());
            self.account_brand().draw(ui);
            self.account.draw(ui, keys, &server, &classic);
            self.draw_realm_label(ui);
            return false;
        }
        let tree = std::mem::replace(&mut self.tree, Tree { file: String::new(), nodes: Vec::new() });
        let e = self.form.draw(ui, &tree, keys);
        self.tree = tree;
        self.draw_realm_label(ui);
        e.is_some_and(|e| self.event(e))
    }

    /// Brand layer sized for `Account` screens: widens the framed scrim panel from `Panel::login()` to
    /// `Panel::account()` when a panel is enabled, leaving plain/panel-less brands untouched.
    fn account_brand(&self) -> FrontendBrand {
        let mut b = self.form.brand.clone();
        if b.panel.is_some() {
            b.panel = Some(Panel::account());
        }
        b
    }

    /// The preset's realm as one centred line in the bottom band, in the `Instructions` text style.
    /// When a brand backdrop or panel is active, draws a subtle framed dark pill behind the text so it stays
    /// crisp and clearly separated from the main form panel above.
    fn draw_realm_label(&self, ui: &mut Ui<'_>) {
        let Some(label) = &self.realm_label else { return };
        let Some(n) = self.tree.get("Instructions") else { return };
        let style = n.style("style").align(HAlign::Center, VAlign::Center);
        let shown = ui.assets.text(label);
        let h = ui.line_h(&style);
        if self.form.brand.backdrop.is_some() || self.form.brand.panel.is_some() {
            let pad_x = ui.px(44.).round();
            let pad_y = ui.px(16.).round();
            let text_w = ui.text_width(&shown, &style).ceil();
            let pill_w = (text_w + pad_x * 2.).min(ui.w - ui.px(40.));
            let pill_h = (h + pad_y * 2.).round();
            let pill_x = ((ui.w - pill_w) * 0.5).round();
            let pill_y = (ui.h - pill_h - ui.px(24.)).round();
            let fill = [0.035, 0.03, 0.045, 0.80];
            let border = [0.66, 0.50, 0.25, 0.52];
            ui.list.quad(Tex::White, [0.; 4], [pill_x, pill_y, pill_w, pill_h], fill);
            ui.list.quad(Tex::White, [0.; 4], [pill_x, pill_y, pill_w, 1.], border);
            ui.list.quad(Tex::White, [0.; 4], [pill_x, pill_y + pill_h - 1., pill_w, 1.], border);
            if pill_h > 2. {
                ui.list.quad(Tex::White, [0.; 4], [pill_x, pill_y + 1., 1., pill_h - 2.], border);
                ui.list.quad(Tex::White, [0.; 4], [pill_x + pill_w - 1., pill_y + 1., 1., pill_h - 2.], border);
            }
            let band = Rect::new(pill_x, pill_y, pill_w, pill_h);
            ui.text(&shown, &style, band);
            return;
        }
        let band = Rect::new(0., ui.h - h - ui.px(16.), ui.w, h);
        ui.text(&shown, &style, band);
    }

    /// Finish an account request and report whether sign-in started this frame.
    /// A successful password change starts sign-in with the new password; a successful account creation
    /// returns to the sign-in screen prefilled with the created credentials.
    pub(super) fn account_poll(&mut self) -> bool {
        match self.account.poll() {
            Then::Stay => false,
            Then::SignIn(account, password) => {
                self.form.account.set_text(&account);
                self.form.set_password(&password);
                drop(password);
                self.event(LoginEvent::LogIn);
                true
            }
            Then::Created { account, password, email } => {
                self.form.account.set_text(&account);
                self.form.set_password(&password);
                drop(password);
                self.form.message = Some(Message::Info("Account created.".into()));
                self.pending_email = Some((account, email));
                false
            }
        }
    }

    /// After `Reply::Account` (module note); the second value says why a requested password was not kept.
    fn save(&self) -> Result<Option<(PathBuf, Option<String>)>, String> {
        let Some(dir) = &self.save_dir else { return Ok(None) };
        #[cfg(unix)]
        let password = self.form.save_password.then(|| zeroize::Zeroizing::new(self.form.take_password()));
        #[cfg(not(unix))]
        let password = self.form.save_password.then(|| self.form.take_password());
        store_noted(dir, &self.server, self.form.account.text(), password.as_ref().map(|p| p.as_str())).map(Some)
    }
}

/// The realm window's start: the earlier path with `--credentials-stdin` (`creds`, unless `screen`), else the sign-in
/// screen and a worker that waits for it. `screen` with `creds`: the headless check types them into the screen.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn start(assets: &Assets, server: &str, creds: Option<(String, String)>, create_account: bool, classic: ClassicAuth, screen: bool) -> Result<(Worker, Option<LoginStage>), String> {
    start_with_policy(assets, server, creds, create_account, classic, screen, LoginPolicy::default())
}

pub(super) fn start_with_policy(assets: &Assets, server: &str, creds: Option<(String, String)>, create_account: bool, classic: ClassicAuth, screen: bool, policy: LoginPolicy) -> Result<(Worker, Option<LoginStage>), String> {
    match creds {
        Some((account, password)) if !screen => Ok((Worker::spawn_with_email_policy(server.into(), account, password, create_account, classic, policy.require_email), None)),
        script => {
            // the headless check saves only into a moved settings folder (`D2R_SETTINGS_DIR`), never the user's
            let check = script.is_some();
            let moved = std::env::var_os(d2r_ui::options::store::file::DIR_ENV).is_some_and(|d| !d.is_empty());
            let save_dir = (!check || moved).then(d2r_ui::options::store::file::settings_dir).flatten();
            let mut stage = LoginStage::new(assets, server, classic, save_dir, policy)?;
            stage.script = script;
            Ok((idle_worker(), Some(stage)))
        }
    }
}

/// A worker with no session: its replies end at once and its commands go nowhere (until Log In starts one).
pub(super) fn idle_worker() -> Worker {
    let (commands, _) = mpsc::channel();
    let (_, replies) = mpsc::channel();
    Worker { commands, replies, thread: None }
}

/// The sign-in screen while it is open; true when it drew the frame.
pub(super) fn draw(front: &mut Frontend, ui: &mut Ui<'_>, keys: &[TextKey]) -> bool {
    let Some(stage) = front.login.as_mut() else { return false };
    if stage.draw(ui, keys) {
        front.exit = true;
    }
    true
}

/// The replies of a sign-in under way. A failure before `Reply::Account` stays on
/// the screen with its reason; `Reply::Account` saves the sign-in and closes the screen. None: the reply was taken.
pub(super) fn reply(front: &mut Frontend, r: Reply) -> Option<Reply> {
    let Some(stage) = front.login.as_mut() else { return Some(r) };
    if stage.signing_in.is_none() {
        return Some(r);
    }
    match r {
        Reply::Closed(why, cause) => {
            stage.signing_in = None;
            stage.form.busy = false;
            stage.form.clear_password();
            stage.form.focus = match &cause {
                CloseCause::AccountLogon { code: logon::NO_ACCOUNT, .. } => login::Field::Account,
                _ if stage.form.account.is_empty() => login::Field::Account,
                _ => login::Field::Password,
            };
            // After REGISTER the sign-in ends with no message (account module note)
            stage.account.commands = None;
            stage.account.open = false;
            stage.form.message = if std::mem::take(&mut stage.account.registered) {
                None
            } else if std::mem::take(&mut stage.account.cancelled_email) {
                Some(Message::Info("Email registration cancelled.".into()))
            } else {
                Some(Message::Error(sign_in_text(&why, &cause)))
            };
            front.games.clear();
            front.details = None;
            front.lobby.selected = None;
            front.clear_regions();
            None
        }
        Reply::Email(r) => {
            stage.account.email_reply(r);
            None
        }
        Reply::Status(s) => {
            stage.form.message = Some(Message::Info(s.clone()));
            Some(Reply::Status(s))
        }
        Reply::Account(a) => {
            match stage.save() {
                Ok(Some((path, note))) => {
                    let saved = stage.form.save_password && note.is_none();
                    eprintln!("realm: sign-in saved to {} (password {})", path.display(), if saved { PASSWORD_BACKEND } else { "not saved" });
                    if let Some(why) = note {
                        eprintln!("realm: the password was not saved ({why}); the account name was");
                        front.notice = Some(Modal::message(format!("The account name was saved, but the password could not be saved: {why}")));
                    }
                }
                Ok(None) => {}
                Err(e) => eprintln!("realm: the sign-in was not saved: {e}"),
            }
            stage.form.clear_password();
            stage.account.commands = None;
            front.games.clear();
            front.details = None;
            front.lobby.selected = None;
            front.clear_regions();
            front.login = None;
            Some(Reply::Account(a))
        }
        other => Some(other),
    }
}

/// The worker a Log In started.
pub(super) fn take_worker(front: &mut Frontend) -> Option<Worker> {
    front.login.as_mut().and_then(|s| s.worker.take())
}

/// Local validation run before connecting to the BNCS gateway or sending SID_CREATEACCOUNT2.
pub(super) fn validate_create_account(account: &str, password: &str, email: &str) -> Result<(), String> {
    let n = account.chars().count();
    if n < 2 {
        return Err("@stratleasttwochars".into());
    }
    if n > 15 {
        return Err("@strnomorethantwenty".into());
    }
    if password.is_empty() {
        return Err("Please enter a password.".into());
    }
    if email.is_empty() {
        return Err("An e-mail address is required to create an account.".into());
    }
    if !d2r_ui::frontend::account::valid_email(email) {
        return Err("Please enter a valid e-mail address (for example, name@example.com).".into());
    }
    Ok(())
}

/// BNCS account creation followed by logon and SID_SETEMAIL with the validated non-empty e-mail address.
/// Validates locally first so zero network traffic or SID_CREATEACCOUNT2 packets are ever sent without
/// a valid e-mail address.
pub(super) fn create_account(server: &str, account: &str, password: String, email: &str, classic: ClassicAuth) -> Result<(), String> {
    validate_create_account(account, &password, email)?;
    let mut bncs = super::worker::connect_gateway(server, classic).map_err(|e| create_text(&e, false))?;
    let nls = bncs.logon_type() != 0; // 0 selects SID_CREATEACCOUNT2, otherwise SID_AUTH_ACCOUNTCREATE.
    bncs.create_account(account, &password).map(|_| ()).map_err(|e| create_text(&e, nls))?;
    // 1.14d BNCS SID_SETEMAIL (0x59) binds an address to the logged-on account only, so log on
    // immediately on the same session and send the validated non-empty e-mail without prompting again.
    let logon = bncs.logon(account, &password);
    drop(password);
    finish_created_account_session(
        &mut bncs,
        logon,
        email,
        nls,
        crate::realm_proof::complete_gateway_identity,
    )
}

/// Runs post-create identity verification and `SID_SETEMAIL` after `SID_CREATEACCOUNT2` already succeeded.
/// A refused or failed identity proof is never swallowed: it tells the user the account exists while surfacing
/// why identity binding and e-mail registration did not complete.
pub(super) fn finish_created_account_session(
    bncs: &mut d2_bnet::session::BncsSession,
    logon: d2_bnet::session::RealmResult<()>,
    email: &str,
    nls: bool,
    mut complete_identity: impl FnMut(&mut d2_bnet::session::BncsSession) -> d2_bnet::session::RealmResult<()>,
) -> Result<(), String> {
    match logon {
        Ok(()) => {
            if let Err(e) = complete_identity(bncs) {
                eprintln!("realm account: post-create identity verification failed ({e})");
                return Err(post_create_identity_text(&e));
            }
            let mut asked = bncs.take_email_request();
            if !asked {
                let _ = bncs.pump(std::time::Duration::from_millis(50));
                asked = bncs.take_email_request();
            }
            if let Err(e) = bncs.set_email(email) {
                if asked {
                    return Err(create_text(&e, nls));
                }
            } else {
                // Let servers such as PvPGN persist SID_SETEMAIL before closing. Gateways that do not
                // implement SID_SETEMAIL (such as local d2-gateway) may close the socket on 0x59, which
                // is harmless because the account is already created.
                let _ = bncs.pump(std::time::Duration::from_millis(200));
            }
            crate::realm_proof::finish_quic_bncs(bncs);
            Ok(())
        }
        Err(e) => {
            eprintln!("realm account: post-create logon skipped SID_SETEMAIL on this session ({e})");
            Ok(())
        }
    }
}

fn post_create_identity_text(e: &RealmError) -> String {
    let reason = match e {
        RealmError::Io(_) | RealmError::Timeout { .. } | RealmError::Closed => {
            "Connection to the realm was lost during Battle.net identity verification.".into()
        }
        other => super::worker::describe(other),
    };
    format!("Account created, but e-mail registration was skipped: {reason}")
}

/// `nls`: the session's logon type is NLS (SID_AUTH_ACCOUNTCREATE), where codes 7 and 8 mean other things.
fn create_text(e: &RealmError, nls: bool) -> String {
    match e {
        // A refused version check, whose codes overlap the account-creation codes
        RealmError::Refused { step: "version check" | "realm identity", .. } => super::worker::describe(e),
        RealmError::Refused { code, .. } => match *code {
            ac::NLS_NAME_TOO_SHORT if nls => "@stratleasttwochars".into(),
            ac::NLS_INVALID_CHARACTERS if nls => "The account name contains invalid characters.".into(),
            ac::ADJACENT_PUNCTUATION => "The account name contains adjacent punctuation.".into(),
            ac::TOO_MUCH_PUNCTUATION => "The account name contains too much punctuation.".into(),
            // 1: BNETDocs "too short", realmd "name taken"; names under two characters are not sent (module note)
            ac::NAME_TOO_SHORT | ac::EXISTS => "@strcharfailedduetoname".into(),
            ac::INVALID_CHARACTERS => "The account name contains invalid characters.".into(),
            ac::BANNED_WORD | ac::NLS_BANNED_WORD => "The account name contains a banned word.".into(),
            ac::STILL_BEING_CREATED => "The account is still being created.".into(),
            ac::TOO_FEW_ALPHANUMERICS | ac::NLS_TOO_FEW_ALPHANUMERICS => "The account name has too few letters or digits.".into(),
            ac::NLS_ADJACENT_PUNCTUATION => "The account name contains adjacent punctuation.".into(),
            ac::NLS_TOO_MUCH_PUNCTUATION => "The account name contains too much punctuation.".into(),
            _ => super::worker::describe(e),
        },
        RealmError::Io(_) | RealmError::Timeout { .. } | RealmError::Closed => "@strcantconnectserver".into(),
        other => super::worker::describe(other),
    }
}

/// d2-gateway's `CLOSED` texts that are not an account closure, shown as sent.
const OPEN_ACCOUNT_REFUSALS: [&str; 5] = [
    "Account already in use.",
    "Account banned.",
    "Too many logon attempts. Try again later.",
    "This realm requires a QUIC connection.",
    "Realm temporarily unavailable.",
];

/// The text of a failed sign-in (`worker::describe` of the session's error).
fn sign_in_text(why: &str, cause: &CloseCause) -> String {
    match cause {
        CloseCause::AccountLogon { code: logon::NO_ACCOUNT, .. } => "@straccountdoesnotexist".into(),
        CloseCause::AccountLogon { code: logon::WRONG_PASSWORD, .. } => "@strwrongpassword".into(),
        CloseCause::AccountLogon { code: logon::CLOSED, info } => {
            // Some realms reuse this code for other refusals. Keep the supplied wording.
            let reason = info.as_deref().unwrap_or("");
            let refusals = [
                "Account already in use.",
                "Account banned.",
                "Too many logon attempts. Try again later.",
                "This realm requires a QUIC connection.",
                "Realm temporarily unavailable.",
            ];
            if refusals.iter().any(|text| text.eq_ignore_ascii_case(reason)) {
                return reason.to_owned();
            }
            let reason = if reason.eq_ignore_ascii_case("Account closed.") { "" } else { reason };
            format!("This account has been closed. {reason}").trim_end().to_string()
        }
        CloseCause::AccountLogon { code: logon::UPGRADE, .. } => "This account must be upgraded before you can sign in.".into(),
        CloseCause::Connection => "@strcantconnectserver".into(),
        _ if why.trim().is_empty() => "Connection to the realm was lost.".into(),
        _ => why.to_string(),
    }
}

/// One server's saved sign-in.
#[derive(Debug, PartialEq, Eq)]
pub struct Saved {
    pub account: String,
    pub password: Option<String>,
}

fn path(dir: &Path) -> PathBuf {
    dir.join(SAVE_FILE)
}

/// How the saved password is protected, for the log line.
#[cfg(unix)]
pub(super) const PASSWORD_BACKEND: &str = "sealed to this Linux user and machine (0600)";
#[cfg(not(unix))]
pub(super) const PASSWORD_BACKEND: &str = "encrypted with DPAPI";

/// The saved sign-in for `server`; a password that does not decrypt (another user, another machine) is dropped.
#[cfg(unix)]
pub fn load(dir: &Path, server: &str) -> Option<Saved> {
    sealed::load(dir, server)
}

/// The saved sign-in for `server`; a password that does not decrypt (another user, another machine) is dropped.
#[cfg(not(unix))]
pub fn load(dir: &Path, server: &str) -> Option<Saved> {
    let text = std::fs::read_to_string(path(dir)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let entry = v.get("servers")?.get(server)?;
    let account = entry.get("account")?.as_str()?.to_string();
    let password = entry.get("password_dpapi").and_then(|p| p.as_str()).and_then(|hex| {
        let blob = from_hex(hex)?;
        match dpapi::unprotect(&blob) {
            Ok(bytes) => String::from_utf8(bytes).ok(),
            Err(e) => {
                eprintln!("realm: the saved password could not be decrypted ({e}); type it again");
                None
            }
        }
    });
    Some(Saved { account, password })
}

/// Stores `server`'s sign-in (module note) and returns the file, with why a requested password was not kept.
#[cfg(unix)]
fn store_noted(dir: &Path, server: &str, account: &str, password: Option<&str>) -> Result<(PathBuf, Option<String>), String> {
    sealed::store(dir, server, account, password)
}

/// Stores `server`'s sign-in (module note) and returns the file, with why a requested password was not kept.
#[cfg(not(unix))]
fn store_noted(dir: &Path, server: &str, account: &str, password: Option<&str>) -> Result<(PathBuf, Option<String>), String> {
    store(dir, server, account, password).map(|file| (file, None))
}

/// Stores `server`'s sign-in (module note) and returns the file; a password that cannot be sealed is reported on stderr.
#[cfg(unix)]
#[cfg_attr(not(test), allow(dead_code))]
pub fn store(dir: &Path, server: &str, account: &str, password: Option<&str>) -> Result<PathBuf, String> {
    let (file, note) = store_noted(dir, server, account, password)?;
    if let Some(why) = note {
        eprintln!("realm: the password was not saved ({why}); the account name was");
    }
    Ok(file)
}

/// Stores `server`'s sign-in (module note) and returns the file.
#[cfg(not(unix))]
pub fn store(dir: &Path, server: &str, account: &str, password: Option<&str>) -> Result<PathBuf, String> {
    let file = path(dir);
    let mut v: serde_json::Value = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| serde_json::json!({}));
    if !v.get("servers").is_some_and(serde_json::Value::is_object) {
        v["servers"] = serde_json::json!({});
    }
    let mut entry = serde_json::json!({ "account": account });
    if let Some(p) = password {
        entry["password_dpapi"] = serde_json::Value::String(to_hex(&dpapi::protect(p.as_bytes())?));
    }
    v["servers"][server] = entry;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let text = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
    std::fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(file)
}

fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// Windows DPAPI, current-user scope (module note).
#[cfg(not(unix))]
pub mod dpapi {
    #[cfg(windows)]
    use windows_sys::Win32::Foundation::{GetLastError, LocalFree};
    #[cfg(windows)]
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};

    #[cfg(windows)]
    fn call(data: &[u8], protect: bool) -> Result<Vec<u8>, String> {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let entropy = CRYPT_INTEGER_BLOB { cbData: super::ENTROPY.len() as u32, pbData: super::ENTROPY.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        // SAFETY: the input blobs point at live slices for the call; the output blob is LocalAlloc'd by the system,
        // copied out and freed once.
        let ok = unsafe {
            if protect {
                CryptProtectData(&input, std::ptr::null(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            } else {
                CryptUnprotectData(&input, std::ptr::null_mut(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            }
        };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            return Err(format!("{} failed (Windows error {code})", if protect { "CryptProtectData" } else { "CryptUnprotectData" }));
        }
        let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
        unsafe { LocalFree(out.pbData as _) };
        Ok(bytes)
    }

    /// Encrypts for the current Windows user.
    pub fn protect(data: &[u8]) -> Result<Vec<u8>, String> {
        #[cfg(windows)]
        return call(data, true);
        #[cfg(not(windows))]
        {
            let _ = data;
            Err("Save password needs Windows DPAPI".into())
        }
    }

    /// Decrypts a [`protect`] blob of the current Windows user.
    pub fn unprotect(blob: &[u8]) -> Result<Vec<u8>, String> {
        #[cfg(windows)]
        return call(blob, false);
        #[cfg(not(windows))]
        {
            let _ = blob;
            Err("Save password needs Windows DPAPI".into())
        }
    }
}

#[cfg(test)]
pub(super) fn bare_login(server: &str) -> LoginStage {
    bare_login_with_policy(server, LoginPolicy::default())
}

#[cfg(test)]
pub(super) fn bare_login_with_policy(server: &str, policy: LoginPolicy) -> LoginStage {
    let mut form = Login::default();
    form.has_registration_url = policy.registration_url.is_some();
    let mut account = AccountStage::empty();
    account.set_require_email(policy.require_email);
    LoginStage {
        form,
        tree: Tree { file: String::new(), nodes: Vec::new() },
        server: server.into(),
        classic: ClassicAuth::default(),
        policy,
        signing_in: None,
        worker: None,
        pending_email: None,
        opening_browser: None,
        browser_opener: None,
        save_dir: None,
        script: None,
        account,
        realm_label: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::worker;
    use d2_bnet::session::{BncsSession, Config};

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lobby-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_round_trip_and_the_file_holds_no_plain_password() {
        let phrase = "Pässw0rd-lobby";
        let blob = dpapi::protect(phrase.as_bytes()).expect("protect");
        assert!(!blob.windows(phrase.len()).any(|w| w == phrase.as_bytes()));
        assert_eq!(dpapi::unprotect(&blob).expect("unprotect"), phrase.as_bytes());
        // another entropy or a changed blob does not decrypt
        let mut bad = blob.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0x55;
        assert!(dpapi::unprotect(&bad).is_err());

        let dir = temp("save");
        store(&dir, "realm.test", "acc", Some(phrase)).expect("store");
        store(&dir, "other", "acc2", None).expect("store");
        let text = std::fs::read_to_string(dir.join(SAVE_FILE)).unwrap();
        assert!(!text.contains(phrase) && !text.contains(&to_hex(phrase.as_bytes())), "plain password in the file");
        assert!(text.contains("\"acc\""));
        assert_eq!(load(&dir, "realm.test"), Some(Saved { account: "acc".into(), password: Some(phrase.into()) }));
        assert_eq!(load(&dir, "other"), Some(Saved { account: "acc2".into(), password: None }));
        // unchecking Save password removes it
        store(&dir, "realm.test", "acc", None).expect("store");
        assert_eq!(load(&dir, "realm.test"), Some(Saved { account: "acc".into(), password: None }));
        assert_eq!(load(&dir, "missing"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn unix_store_and_load_keep_the_account_and_seal_the_password() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp("unix-save");
        let phrase = "Pässw0rd-lobby";
        let file = store(&dir, "realm.test", "acc", Some(phrase)).expect("store");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains(phrase) && !text.contains(&to_hex(phrase.as_bytes())), "plain password in the file");
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o7777, 0o600);
        let back = load(&dir, "realm.test").expect("account");
        assert_eq!(back.account, "acc");
        // a host without a machine-id seals nothing: the account is still saved
        assert_eq!(back.password.is_some(), text.contains("password_sealed"));
        store(&dir, "realm.test", "acc", None).expect("store");
        assert_eq!(load(&dir, "realm.test"), Some(Saved { account: "acc".into(), password: None }));
        assert!(!dir.join("realm-login1300.key").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_seal_failure_after_the_account_reply_shows_a_notice() {
        use super::super::Frontend;
        let dir = temp("seal-notice");
        std::fs::create_dir_all(dir.join("realm-login1300.key")).unwrap();
        let mut f = Frontend { login: Some(bare_login("realm.test")), ..Frontend::default() };
        {
            let st = f.login.as_mut().unwrap();
            st.save_dir = Some(dir.clone());
            st.form.account.set_text("acc");
            st.form.set_password("pw");
            st.form.save_password = true;
            st.signing_in = Some("acc".into());
        }
        f.reply(Reply::Account("acc".into()));
        assert!(f.login.is_none());
        let notice = f.notice.as_ref().expect("a visible notice when the password could not be sealed");
        assert!(notice.prompt.starts_with("The account name was saved, but the password could not be saved: "), "{}", notice.prompt);
        assert_eq!(load(&dir, "realm.test"), Some(Saved { account: "acc".into(), password: None }));
        let _ = std::fs::remove_dir_all(&dir);

        // no password requested: no notice
        let dir = temp("seal-quiet");
        let mut f = Frontend { login: Some(bare_login("realm.test")), ..Frontend::default() };
        {
            let st = f.login.as_mut().unwrap();
            st.save_dir = Some(dir.clone());
            st.form.account.set_text("acc");
            st.form.save_password = false;
            st.signing_in = Some("acc".into());
        }
        f.reply(Reply::Account("acc".into()));
        assert!(f.notice.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn answer_texts() {
        let text = |e: RealmError| sign_in_text(&worker::describe(&e), &CloseCause::of(&e));
        let refused_logon = |code, info: Option<&str>| RealmError::Refused { step: "account logon", code, info: info.map(Into::into) };
        assert_eq!(text(refused_logon(logon::WRONG_PASSWORD, None)), "@strwrongpassword");
        assert_eq!(text(refused_logon(logon::NO_ACCOUNT, None)), "@straccountdoesnotexist");
        assert_eq!(text(refused_logon(logon::UPGRADE, None)), "This account must be upgraded before you can sign in.");
        assert_eq!(text(refused_logon(0x07, None)), "The realm refused the account logon (code 0x07).");
        assert_eq!(text(refused_logon(0x07, Some("Try later."))), "The realm refused the account logon (code 0x07): Try later.");
        assert_eq!(text(refused_logon(logon::CLOSED, Some("banned"))), "This account has been closed. banned");
        assert_eq!(text(refused_logon(logon::CLOSED, None)), "This account has been closed.");
        for reason in [
            "Account already in use.",
            "ACCOUNT ALREADY IN USE.",
            "Account banned.",
            "Too many logon attempts. Try again later.",
            "This realm requires a QUIC connection.",
            "Realm temporarily unavailable.",
        ] {
            assert_eq!(text(refused_logon(logon::CLOSED, Some(reason))), reason);
        }
        for reason in ["Account closed.", "ACCOUNT CLOSED.", ""] {
            assert_eq!(text(refused_logon(logon::CLOSED, Some(reason))), "This account has been closed.");
        }
        assert_eq!(text(refused_logon(logon::CLOSED, Some("Account closed. See support."))),
            "This account has been closed. Account closed. See support.");
        assert_eq!(text(RealmError::Io(std::io::Error::from(std::io::ErrorKind::ConnectionRefused))), "@strcantconnectserver");
        assert_eq!(text(RealmError::Timeout { step: "account logon" }), "@strcantconnectserver");
        assert_eq!(text(RealmError::Closed), "@strcantconnectserver");
        // the same code at another step is the worker's text
        let realm = RealmError::Refused { step: "realm logon", code: 2, info: None };
        assert_eq!(text(realm), "The realm refused the realm logon (code 0x02).");
        // an installed notice text does not hide a connection failure
        assert_eq!(sign_in_text("Connection lost", &CloseCause::Connection), "@strcantconnectserver");
        let refused = |code| RealmError::Refused { step: "account creation", code, info: None };
        assert_eq!(create_text(&refused(4), false), "@strcharfailedduetoname");
        assert_eq!(create_text(&refused(1), false), "@strcharfailedduetoname");
        assert_eq!(create_text(&refused(7), false), "The account name contains adjacent punctuation.");
        assert_eq!(create_text(&refused(8), false), "The account name contains too much punctuation.");
        assert_eq!(create_text(&refused(7), true), "@stratleasttwochars");
        assert_eq!(create_text(&refused(8), true), "The account name contains invalid characters.");
        assert_eq!(create_text(&refused(0x30), false), "The realm refused the account creation (code 0x30).");
        assert_eq!(create_text(&RealmError::Closed, false), "@strcantconnectserver");
        // A refused version check with a low code is not an account-name refusal
        let version = RealmError::Refused { step: "version check", code: 1, info: None };
        assert_eq!(create_text(&version, false), "The realm did not accept this client's Diablo II 1.14d version answer. (code 0x001)");
        assert_eq!(text(RealmError::Refused { step: "version check", code: 0x200, info: None }), "The realm asks for a valid classic CD key. This client does not send CD keys. (code 0x200)");
        assert_eq!(sign_in_text("   ", &CloseCause::Other), "Connection to the realm was lost.");
    }

    #[test]
    fn account_logon_refusals_do_not_claim_a_closure_the_server_did_not() {
        let text = |code, info: Option<&str>| {
            let e = RealmError::Refused { step: "account logon", code, info: info.map(Into::into) };
            sign_in_text(&worker::describe(&e), &CloseCause::of(&e))
        };
        for info in [
            "Account already in use.",
            "ACCOUNT ALREADY IN USE.",
            "Account banned.",
            "Too many logon attempts. Try again later.",
            "This realm requires a QUIC connection.",
            "Realm temporarily unavailable.",
        ] {
            assert_eq!(text(logon::CLOSED, Some(info)), info);
        }
        assert_eq!(text(logon::CLOSED, Some("Account closed.")), "This account has been closed.");
        assert_eq!(text(logon::CLOSED, Some("")), "This account has been closed.");
        assert_eq!(text(logon::CLOSED, Some("violation")), "This account has been closed. violation");
        assert_eq!(text(logon::UPGRADE, None), "This account must be upgraded before you can sign in.");
        assert_eq!(text(0x07, None), "The realm refused the account logon (code 0x07).");
        assert_eq!(text(0x07, Some("Try later.")), "The realm refused the account logon (code 0x07): Try later.");
    }

    #[test]
    fn realm_identity_refusals_reach_the_sign_in_screen_in_clear_words() {
        let identity = |code| RealmError::Refused { step: "realm identity", code, info: None };
        let shown = |e: &RealmError| sign_in_text(&crate::realm_ui::refusals::notice(e, &Default::default()), &CloseCause::of(e));
        let expected = [
            (1, "Battle.net identity verification failed. Please check your Battle.net login and try again."),
            (2, "This realm account is bound to another Battle.net identity."),
            (3, "Battle.net identity verification expired. Please try signing in again."),
            (4, "This realm refused the Battle.net identity proof because it was not required."),
            (9, "Battle.net identity verification was refused by the realm."),
        ];
        for (code, text) in expected {
            let e = identity(code);
            assert_eq!(CloseCause::of(&e), CloseCause::Other);
            assert_eq!(shown(&e), text);
            assert_eq!(create_text(&e, false), text);
            assert_eq!(create_text(&e, true), text);
            assert_eq!(
                post_create_identity_text(&e),
                format!("Account created, but e-mail registration was skipped: {text}")
            );
            assert!(!text.starts_with('@') && !text.contains("0x"), "{text}");
        }
        // The local no-identity texts are shown as written, not as a protocol error.
        for message in [crate::realm_proof::IDENTITY_REQUIRED_MESSAGE, d2_gs::d2r::SESSION_EXPIRED_MESSAGE] {
            let e = RealmError::Protocol(message.into());
            assert_eq!(shown(&e), message);
            assert_eq!(
                post_create_identity_text(&e),
                format!("Account created, but e-mail registration was skipped: {message}")
            );
        }
        assert!(
            post_create_identity_text(&RealmError::Closed).starts_with("Account created, but e-mail registration was skipped:")
        );
    }

    #[test]
    fn login_failure_recovers_focus_and_clears_stale_games_on_reconnect() {
        use super::super::Frontend;
        use d2r_ui::frontend::RegionOption;
        use d2r_ui::frontend::lobby::{GameDetailsRow, GameRow};

        let mut f = Frontend { login: Some(bare_login("realm.test")), ..Frontend::default() };
        f.games = vec![GameRow { name: "old-game".into(), players: 2, ..Default::default() }];
        f.details = Some(GameDetailsRow { name: "old-game".into(), ..Default::default() });
        f.lobby.selected = Some("old-game".into());
        f.regions = vec![RegionOption::auto()];
        f.lobby.set_regions(f.regions.clone());
        f.play_difficulty.set_regions(f.regions.clone());

        // Wrong password clears password, focuses Password box, and clears stale game list and regions.
        {
            let st = f.login.as_mut().unwrap();
            st.form.account.set_text("acc");
            st.form.set_password("badpw");
            st.form.focus = login::Field::Account;
            st.form.busy = true;
            st.signing_in = Some("acc".into());
        }
        let wrong = RealmError::Refused { step: "account logon", code: logon::WRONG_PASSWORD, info: None };
        f.reply(Reply::Closed(worker::describe(&wrong), CloseCause::of(&wrong)));
        assert_eq!(f.login.as_ref().unwrap().form.focus, login::Field::Password);
        assert!(f.games.is_empty() && f.details.is_none() && f.lobby.selected.is_none());
        assert!(f.regions.is_empty() && f.lobby.regions.is_empty() && f.play_difficulty.regions.is_empty());

        // Unknown account focuses Account box so user can immediately fix the typo.
        {
            let st = f.login.as_mut().unwrap();
            st.form.set_password("pw");
            st.form.focus = login::Field::Password;
            st.form.busy = true;
            st.signing_in = Some("acc".into());
        }
        let missing = RealmError::Refused { step: "account logon", code: logon::NO_ACCOUNT, info: None };
        f.reply(Reply::Closed(worker::describe(&missing), CloseCause::of(&missing)));
        assert_eq!(f.login.as_ref().unwrap().form.focus, login::Field::Account);

        // Successful reconnect also clears any stale game list / details / selection / regions.
        f.games = vec![GameRow { name: "stale-again".into(), players: 1, ..Default::default() }];
        f.details = Some(GameDetailsRow { name: "stale-again".into(), ..Default::default() });
        f.lobby.selected = Some("stale-again".into());
        f.regions = vec![RegionOption::auto()];
        f.lobby.set_regions(f.regions.clone());
        f.play_difficulty.set_regions(f.regions.clone());
        {
            let st = f.login.as_mut().unwrap();
            st.form.set_password("goodpw");
            st.form.busy = true;
            st.signing_in = Some("acc".into());
        }
        f.reply(Reply::Account("acc".into()));
        assert!(f.login.is_none());
        assert!(f.games.is_empty() && f.details.is_none() && f.lobby.selected.is_none());
        assert!(f.regions.is_empty() && f.lobby.regions.is_empty() && f.play_difficulty.regions.is_empty());
    }

    /// The screen's state flow over the realm worker's replies (no server: the replies are fed in).
    #[test]
    fn state_flow_failure_stays_success_closes() {
        use super::super::{Frontend, Screen};
        let mut f = Frontend { login: Some(bare_login("realm.test")), ..Frontend::default() };
        // nothing typed: Log In starts nothing; Create Account opens the Create Account form
        let st = f.login.as_mut().unwrap();
        assert!(!st.event(LoginEvent::LogIn));
        assert!(st.worker.is_none() && !st.busy());
        assert!(!st.event(LoginEvent::CreateAccount));
        assert!(st.account.open && st.account.form.form == d2r_ui::frontend::account::Form::CreateAccount);
        assert!(!st.busy());
        st.account.open = false;
        assert!(st.event(LoginEvent::Quit));
        // a one-character name or missing email in Create Account is refused locally; no session starts
        st.form.account.set_text("a");
        st.form.set_password("pw");
        assert!(!st.event(LoginEvent::CreateAccount));
        assert!(st.account.open && st.account.form.submit().is_none());
        assert!(!st.busy());
        assert_eq!(st.account.form.message, Some(Message::Error("@stratleasttwochars".into())));
        st.account.open = false;
        st.form.account.set_text("");
        st.form.clear_password();
        // a sign-in under way (as Log In leaves it)
        let under_way = |f: &mut Frontend| {
            let st = f.login.as_mut().unwrap();
            st.form.account.set_text("acc");
            st.form.set_password("pw");
            st.form.busy = true;
            st.signing_in = Some("acc".into());
        };
        under_way(&mut f);
        f.reply(Reply::Status("Connecting to realm.test".into()));
        assert_eq!(f.login.as_ref().unwrap().form.message, Some(Message::Info("Connecting to realm.test".into())));
        let wrong = RealmError::Refused { step: "account logon", code: logon::WRONG_PASSWORD, info: None };
        f.reply(Reply::Closed(worker::describe(&wrong), CloseCause::of(&wrong)));
        let st = f.login.as_ref().expect("a refused sign-in stays on the screen");
        assert_eq!((st.busy(), st.form.message.clone()), (false, Some(Message::Error("@strwrongpassword".into()))));
        assert!(f.notice.is_none() && f.screen == Screen::Connecting && !f.exit);
        // the right password: Account closes the screen, the list opens character select
        under_way(&mut f);
        f.reply(Reply::Motd(String::new()));
        assert!(f.login.is_some());
        f.reply(Reply::Account("acc".into()));
        assert!(f.login.is_none());
        assert_eq!(f.account, "acc");
        f.reply(Reply::Characters(Vec::new()));
        assert_eq!(f.screen, Screen::Select);
        // with no screen, replies pass unchanged (the --credentials-stdin path)
        let mut f = Frontend::default();
        f.reply(Reply::Closed("gone".into(), CloseCause::Other));
        assert_eq!(f.screen, Screen::Closed);
    }

    #[test]
    fn news_motd_draws_mixed_colours_across_lines_after_realm_reply() {
        use super::super::{Frontend, GameReader, Input, Layouts, Overlay, Screen};
        use d2r_ui::{draw::Tex, frontend::tree};

        d2r_assets::gamefiles::require();
        let mut overlay = Overlay::new(Box::new(GameReader::new().unwrap()), None).unwrap();
        overlay.assets.set_large_font(false);
        crate::ui::menu::configure_realm(&mut overlay);
        let layouts = Layouts::load(&overlay.assets).unwrap();
        let mut front = Frontend { screen: Screen::Select, busy: false, ..Frontend::default() };
        let style = layouts.ribbon.get("MotDBodyText").unwrap().style("style");
        let input = Input { cursor: [-1., -1.], ..Input::default() };
        let mut draw = |news: String| {
            front.reply(Reply::Motd(news));
            front.reply(Reply::RealmMotd("Other".into()));
            let mut ink = Vec::new();
            overlay.custom(&input, 1920, 1080, |ui| {
                front.draw(ui, &layouts, &[]);
                let view = tree::rect(ui, layouts.ribbon.get("MotDScrollView").unwrap(), [0., 0.]);
                for q in &ui.list.quads {
                    let [x, y, w, h] = q.dst;
                    if matches!(q.tex, Tex::Glyphs) && view.contains([x + w / 2., y + h / 2.])
                        && !style.shadow.is_some_and(|(s, _)| s[..3] == q.tint[..3])
                    {
                        ink.push((q.src, q.tint));
                    }
                }
            });
            ink
        };
        // Same atlas, plain reference. Pipe alpha is ignored, the colour crosses CRLF,
        // inline 7 replaces it, and reset returns to the installed ribbon style.
        let mut expected = draw("A\r\nBCD".into());
        assert_eq!(expected.len(), 4);
        assert!(expected.iter().all(|(_, tint)| *tint == style.color));
        expected[0].1 = [54. / 255., 169. / 255., 196. / 255., 1.];
        expected[1].1 = expected[0].1;
        expected[2].1 = [208. / 255., 194. / 255., 125. / 255., 1.];
        let news = d2_bnet::wire::bytes_text(b"|c8036a9C4A\r\nB\xffc7C|rD");
        assert_eq!(draw(news), expected);
    }

    /// The exact Asgard (PvPGN 1.99.7.2.1-PRO) message of the day from a realm
    /// screenshot. No code is drawn as text: the drawn glyphs equal those of the stripped text,
    /// the six template colours and the final white appear in order, and white lasts into the user count.
    /// Writes the CPU raster `realm-motd-asgard.png` (`D2R_UI_DUMP_DIR`, else TEMP) for the visual check.
    #[test]
    fn asgard_motd_draws_its_pipe_colours_and_never_the_codes() {
        use super::super::{Frontend, GameReader, Input, Layouts, Overlay, Screen};
        use d2r_ui::{draw::Tex, frontend::tree};

        const CODED: &str = "|c00FF0000Welcome |c00FF9933to |c0000CCFFthe |c00FF66FFPvPGN Custom |c0000CC00Version \
            |c009999FFPvPGN 1.99.7.2.1-PRO |c00FFFFFF\r\n\r\nThere are currently 1 user(s) in 0 games of Diablo II \
            Lord of Destruction, and 1 user(s) playing 0 games and chatting in 44 channels.";
        d2r_assets::gamefiles::require();
        let mut overlay = Overlay::new(Box::new(GameReader::new().unwrap()), None).unwrap();
        overlay.assets.set_large_font(false);
        crate::ui::menu::configure_realm(&mut overlay);
        let layouts = Layouts::load(&overlay.assets).unwrap();
        let mut front = Frontend { screen: Screen::Select, busy: false, ..Frontend::default() };
        let style = layouts.ribbon.get("MotDBodyText").unwrap().style("style");
        let input = Input { cursor: [-1., -1.], ..Input::default() };
        let mut draw = |news: &str| {
            front.reply(Reply::Motd(news.into()));
            let mut ink = Vec::new();
            let out = overlay.custom(&input, 1920, 1080, |ui| {
                front.draw(ui, &layouts, &[]);
                let view = tree::rect(ui, layouts.ribbon.get("MotDScrollView").unwrap(), [0., 0.]);
                for q in &ui.list.quads {
                    let [x, y, w, h] = q.dst;
                    if matches!(q.tex, Tex::Glyphs) && view.contains([x + w / 2., y + h / 2.])
                        && !style.shadow.is_some_and(|(s, _)| s[..3] == q.tint[..3])
                    {
                        ink.push((q.src, q.tint));
                    }
                }
            });
            (ink, out.list)
        };
        let plain: String = {
            let mut rest = CODED;
            let mut s = String::new();
            while let Some(c) = rest.chars().next() {
                if let Some(after) = rest.strip_prefix("|c") {
                    rest = &after[8..];
                    continue;
                }
                s.push(c);
                rest = &rest[c.len_utf8()..];
            }
            s
        };
        assert!(!plain.contains('|'));
        let (reference, _) = draw(&plain);
        let (coloured, list) = draw(CODED);
        assert!(reference.len() > 40, "the message of the day draws: {} glyphs", reference.len());
        let glyphs: Vec<_> = coloured.iter().map(|(src, _)| *src).collect();
        let plain_glyphs: Vec<_> = reference.iter().map(|(src, _)| *src).collect();
        assert_eq!(glyphs, plain_glyphs, "the same glyphs as the stripped text: no code is drawn");
        let rgb = |v: u32| [((v >> 16) & 0xFF) as f32 / 255., ((v >> 8) & 0xFF) as f32 / 255., (v & 0xFF) as f32 / 255., 1.];
        let expected: Vec<[f32; 4]> =
            [0xFF0000, 0xFF9933, 0x00CCFF, 0xFF66FF, 0x00CC00, 0x9999FF, 0xFFFFFF].into_iter().map(rgb).collect();
        let mut order: Vec<[f32; 4]> = Vec::new();
        for (_, tint) in &coloured {
            if order.last() != Some(tint) {
                order.push(*tint);
            }
        }
        assert_eq!(order, expected, "each template colour once, in order, then white to the end");
        let dir = std::env::var_os("D2R_UI_DUMP_DIR").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("realm-motd-asgard.png");
        d2r_ui::frontend::write_png(&path, &list, overlay.glyphs(), 1920, 1080).expect("png");
        println!("realm-color-codes: CPU raster {}", path.display());
    }

    #[test]
    fn hex_round_trip() {
        assert_eq!(from_hex(&to_hex(&[0, 1, 0xab, 0xff])), Some(vec![0, 1, 0xab, 0xff]));
        assert_eq!(from_hex("abc"), None);
        assert_eq!(from_hex("zz"), None);
    }

    #[test]
    fn registration_url_invokes_browser_opener_and_policy_persists_across_recovery() {
        use std::sync::Mutex;

        let policy = LoginPolicy {
            require_email: true,
            registration_url: Some("https://example.invalid/register".into()),
        };

        let mut stage = bare_login_with_policy("realm.test", policy.clone());
        assert!(stage.form.has_registration_url);
        assert!(stage.account.require_email);
        assert!(stage.account.form.require_email);

        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_ok = Arc::clone(&seen);
        stage.set_browser_opener(move |url| {
            seen_ok.lock().unwrap().push(url.to_string());
            Ok(())
        });
        assert!(!stage.event(LoginEvent::RegisterInBrowser));
        assert_eq!(*seen.lock().unwrap(), ["https://example.invalid/register"]);
        assert_eq!(
            stage.form.message,
            Some(Message::Info("Opened registration page in browser.".into())),
        );

        stage.set_browser_opener(|_| Err("browser unavailable".into()));
        assert!(!stage.event(LoginEvent::RegisterInBrowser));
        assert_eq!(stage.form.message, Some(Message::Error("browser unavailable".into())));

        // Verify LoginStage::recover preserves both flags on the real asset-backed path.
        d2r_assets::gamefiles::require();
        let assets = Assets::load(Box::new(d2r_ui::assets::GameReader::new().unwrap())).unwrap();
        let recovered = LoginStage::recover(
            &assets,
            "realm.test",
            ClassicAuth::default(),
            "acc",
            "Disconnected",
            policy.clone(),
        )
        .expect("recovered login stage");
        assert_eq!(recovered.policy(), &policy);
        assert!(recovered.form.has_registration_url);
        assert!(recovered.account.require_email);
        assert!(recovered.account.form.require_email);
        assert_eq!(recovered.form.account.text(), "acc");
        assert_eq!(recovered.form.message, Some(Message::Error("Disconnected".into())));
    }

    #[test]
    fn cancelling_required_bind_email_aborts_sign_in_cleanly() {
        use super::super::{Cmd, Frontend};
        use super::super::account::EmailReply;
        use d2r_ui::frontend::account::{AccountEvent, Form};

        let policy = LoginPolicy { require_email: true, registration_url: None };
        let mut front = Frontend {
            login: Some(bare_login_with_policy("realm.test", policy)),
            ..Frontend::default()
        };
        let (cmd_tx, cmd_rx) = mpsc::channel();
        {
            let st = front.login.as_mut().unwrap();
            st.form.account.set_text("acc");
            st.form.set_password("pw");
            st.form.busy = true;
            st.signing_in = Some("acc".into());
            st.account.commands = Some(cmd_tx);
            st.account.email_reply(EmailReply::Asked);
            assert!(st.account.open && st.account.form.form == Form::BindEmail);
            st.account.event(AccountEvent::Close, "realm.test", &ClassicAuth::default());
            assert!(!st.account.open);
        }
        assert!(matches!(cmd_rx.try_recv(), Ok(Cmd::Quit)));
        assert!(cmd_rx.try_recv().is_err());

        front.reply(Reply::Closed("Connection closed".into(), CloseCause::Connection));
        let st = front.login.as_ref().expect("stays on sign-in screen");
        assert!(!st.busy());
        assert_eq!(st.form.message, Some(Message::Info("Email registration cancelled.".into())));
    }

    #[test]
    fn create_account_rejects_missing_or_invalid_email_without_connecting() {
        use d2r_ui::frontend::account::{AccountEvent, Form, Request};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let addr = listener.local_addr().unwrap().to_string();
        listener.set_nonblocking(true).unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let accepted_bg = Arc::clone(&accepted);
        let stop_bg = Arc::clone(&stop);
        let bg = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                if listener.accept().is_ok() {
                    accepted_bg.fetch_add(1, Ordering::SeqCst);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        let mut st = bare_login(&addr);
        st.form.account.set_text("newplayer");
        st.form.set_password("secret12");
        assert!(!st.event(LoginEvent::CreateAccount));
        assert!(st.account.open && st.account.form.form == Form::CreateAccount);
        assert_eq!(st.account.form.text(0), "newplayer");
        assert_eq!(st.account.form.text(1), "secret12");
        assert_eq!(st.account.form.text(2), "");

        // Submitting with empty or invalid emails through the form emits zero events and zero connections.
        for bad_email in ["", "notanemail", "@example.com", "user@domain", "user @example.com", "user@example .com"] {
            st.account.form.set_text(2, bad_email);
            assert_eq!(st.account.form.submit(), None, "form must block {bad_email:?}");
            assert!(matches!(st.account.form.message, Some(Message::Error(_))));
            assert!(!st.busy());

            // Defense in depth: even a programmatic AccountEvent::Submit or direct create_account call
            // refuses invalid emails before connecting.
            st.account.event(
                AccountEvent::Submit(Request::CreateAccount {
                    account: "newplayer".into(),
                    password: "secret12".into(),
                    email: bad_email.into(),
                }),
                &addr,
                &ClassicAuth::default(),
            );
            assert!(!st.busy(), "must not spawn network worker for {bad_email:?}");
            assert!(matches!(st.account.form.message, Some(Message::Error(_))));
            assert!(create_account(&addr, "newplayer", "secret12".into(), bad_email, ClassicAuth::default()).is_err());
        }

        std::thread::sleep(Duration::from_millis(40));
        stop.store(true, Ordering::Relaxed);
        let _ = bg.join();
        assert_eq!(accepted.load(Ordering::SeqCst), 0, "must open zero BNCS connections when email is missing or invalid");
    }

    /// Minimal mock BNCS server for verifying CreateAccount -> Logon -> SetEmail packet order
    /// for both PvPGN-style (prompts SID_SETEMAIL) and d2-gateway-style (closes on unsupported 0x59).
    fn run_mock_bncs_server(
        prompt_email_on_logon: bool,
        close_on_set_email: bool,
    ) -> (
        String,
        std::thread::JoinHandle<(Vec<u8>, Vec<String>)>,
    ) {
        use d2_bnet::bncs_client::BncsClient;
        use d2_bnet::bncs_server as bs;
        use d2_bnet::frame::{bncs_frame, split_bncs, PROTOCOL_BNCS};
        use d2_bnet::wire::CBytes;
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock bncs");
        let addr = listener.local_addr().unwrap().to_string();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut proto = [0u8; 1];
            stream.read_exact(&mut proto).expect("protocol byte");
            assert_eq!(proto[0], PROTOCOL_BNCS);

            let mut packets = Vec::new();
            let mut emails = Vec::new();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let send = |stream: &mut std::net::TcpStream, msg: bs::BncsServer| {
                let body = msg.encode_body().unwrap();
                let frame = bncs_frame(msg.id(), &body).unwrap();
                stream.write_all(&frame).unwrap();
            };

            loop {
                match stream.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => break,
                    Err(_) => break,
                }
                while let Some(frame) = split_bncs(&buf).unwrap() {
                    let id = frame.id;
                    let body = frame.body.to_vec();
                    let size = frame.size;
                    buf.drain(..size);
                    packets.push(id);
                    match BncsClient::decode(id, &body).unwrap() {
                        BncsClient::AuthInfo(_) => {
                            send(
                                &mut stream,
                                bs::AuthInfo {
                                    logon_type: 0,
                                    server_token: 0x1234_5678,
                                    mpq_filename: "ver-IX86-1.mpq".into(),
                                    value_string: CBytes(d2_bnet::hash::base64_encode(&[1, 2, 3, 4])),
                                    ..Default::default()
                                }
                                .into(),
                            );
                        }
                        BncsClient::AuthCheck(_) => {
                            send(&mut stream, bs::AuthCheck { result: 0, info: String::new() }.into());
                        }
                        BncsClient::CreateAccount2(_) => {
                            send(&mut stream, bs::CreateAccount2 { status: 0, suggestion: None }.into());
                        }
                        BncsClient::LogonResponse2(_) => {
                            if prompt_email_on_logon {
                                send(&mut stream, bs::SetEmail {}.into());
                            }
                            send(&mut stream, bs::LogonResponse2 { status: 0, info: None }.into());
                        }
                        BncsClient::SetEmail(e) => {
                            emails.push(e.email);
                            if close_on_set_email {
                                return (packets, emails);
                            }
                        }
                        _ => {}
                    }
                }
            }
            (packets, emails)
        });
        (addr, handle)
    }

    #[test]
    fn create_account_sends_create_logon_and_non_empty_set_email_in_order() {
        use d2r_ui::frontend::account::Form;
        use std::time::{Duration, Instant};

        // PvPGN-style gateway: prompts SID_SETEMAIL on logon.
        let (addr, server) = run_mock_bncs_server(true, false);
        let mut st = bare_login(&addr);
        st.form.account.set_text("newhero");
        st.form.set_password("secret12");
        st.event(LoginEvent::CreateAccount);
        assert!(st.account.open && st.account.form.form == Form::CreateAccount);
        st.account.form.set_text(2, "hero@example.com");
        let ev = st.account.form.submit().expect("valid create-account event");
        st.account.event(ev, &addr, &ClassicAuth::default());
        assert!(st.busy());

        let deadline = Instant::now() + Duration::from_secs(5);
        while st.busy() {
            assert!(Instant::now() < deadline, "account creation timed out");
            st.account_poll();
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(!st.account.open, "create account form closes on success");
        assert_eq!(st.form.account.text(), "newhero");
        assert_eq!(st.form.message, Some(Message::Info("Account created.".into())));

        let (packets, emails) = server.join().expect("mock server thread");
        assert_eq!(
            packets,
            vec![0x50, 0x51, 0x3D, 0x3A, 0x59],
            "exact BNCS sequence: AuthInfo, AuthCheck, CreateAccount2, LogonResponse2, SetEmail",
        );
        assert_eq!(emails, vec!["hero@example.com".to_string()], "SID_SETEMAIL must carry the validated non-empty email");

        // Local d2-gateway-style gateway: never prompts 0x59 and closes connection immediately on 0x59.
        let (addr2, server2) = run_mock_bncs_server(false, true);
        create_account(&addr2, "localhero", "secret12".into(), "local@example.com", ClassicAuth::default())
            .expect("d2-gateway-style close on unsupported SID_SETEMAIL must not fail account creation");
        let (packets2, emails2) = server2.join().expect("mock gateway server thread");
        assert_eq!(packets2, vec![0x50, 0x51, 0x3D, 0x3A, 0x59]);
        assert_eq!(emails2, vec!["local@example.com".to_string()]);
    }

    #[test]
    fn email_request_auto_registers_initial_email_and_keeps_bind_email_fallback_for_older_accounts() {
        use super::super::account::{email_request, EmailReply};
        use super::super::Cmd;

        // With initial_email (from Create Account): sends SID_SETEMAIL automatically and never emits EmailReply::Asked.
        let (addr, server) = run_mock_bncs_server(true, false);
        let config = Config::resolve(&addr).unwrap();
        let mut bncs = BncsSession::connect(config).unwrap();
        bncs.logon("newhero", "secret12").unwrap();
        let (_cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
        let (reply_tx, reply_rx) = mpsc::channel::<Reply>();
        email_request(&mut bncs, &cmd_rx, &reply_tx, true, Some("hero@example.com")).expect("auto email registration");
        assert!(reply_rx.try_recv().is_err(), "must not prompt BindEmail a second time");
        drop(bncs);
        let (packets, emails) = server.join().unwrap();
        assert_eq!(packets, vec![0x50, 0x51, 0x3A, 0x59]);
        assert_eq!(emails, vec!["hero@example.com".to_string()]);

        // Without initial_email (older account without bound email): fallback BindEmail prompt still opens.
        let (addr2, server2) = run_mock_bncs_server(true, false);
        let config2 = Config::resolve(&addr2).unwrap();
        let mut bncs2 = BncsSession::connect(config2).unwrap();
        bncs2.logon("oldhero", "secret12").unwrap();
        let (cmd_tx2, cmd_rx2) = mpsc::channel::<Cmd>();
        let (reply_tx2, reply_rx2) = mpsc::channel::<Reply>();
        cmd_tx2.send(Cmd::Email(Some("legacy@example.com".into()))).unwrap();
        let res = email_request(&mut bncs2, &cmd_rx2, &reply_tx2, true, None);
        assert!(matches!(res, Err(RealmError::Closed)), "REGISTER ends sign-in cleanly");
        assert!(matches!(reply_rx2.try_recv(), Ok(Reply::Email(EmailReply::Asked))));
        assert!(matches!(reply_rx2.try_recv(), Ok(Reply::Email(EmailReply::Registered))));
        drop(bncs2);
        let (packets2, emails2) = server2.join().unwrap();
        assert_eq!(packets2, vec![0x50, 0x51, 0x3A, 0x59]);
        assert_eq!(emails2, vec!["legacy@example.com".to_string()]);
    }

    #[test]
    #[ignore = "requires D2R_GATEWAY_EXE pointing to a local d2-gateway.exe binary"]
    fn create_account_and_logon_regression_against_local_d2_gateway() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use std::process::{Command, Stdio};

        let exe = std::env::var("D2R_GATEWAY_EXE").expect("set D2R_GATEWAY_EXE");
        let free_port = || TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (bncs_port, mcp_port, store_port) = (free_port(), free_port(), free_port());
        let db_dir = temp("d2-gateway-create");
        std::fs::create_dir_all(&db_dir).unwrap();
        let db_path = db_dir.join("realm.redb");

        let mut child = Command::new(&exe)
            .args([
                "--database",
                db_path.to_str().unwrap(),
                "--bind",
                &format!("127.0.0.1:{bncs_port}"),
                "--mcp-bind",
                &format!("127.0.0.1:{mcp_port}"),
                "--store-bind",
                &format!("127.0.0.1:{store_port}"),
                "--exit-on-input-end",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn d2-gateway");

        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).expect("read gateway ready line");
        assert!(line.starts_with("gateway listening "), "unexpected gateway banner: {line:?}");

        let server = format!("127.0.0.1:{bncs_port}");
        // Empty email fails locally without creating an account.
        assert!(create_account(&server, "gwtestuser", "secret12".into(), "", ClassicAuth::default()).is_err());

        // Valid email creates the account cleanly even though d2-gateway does not implement SID_SETEMAIL.
        create_account(&server, "gwtestuser", "secret12".into(), "gw@example.com", ClassicAuth::default())
            .expect("create account against local d2-gateway");

        // Duplicate account is now refused, proving SID_CREATEACCOUNT2 persisted in redb.
        assert!(create_account(&server, "gwtestuser", "secret12".into(), "gw@example.com", ClassicAuth::default()).is_err());

        // Immediate fresh logon succeeds cleanly (proving ticket lease was released).
        let config = Config::resolve(&server).unwrap();
        let mut bncs = BncsSession::connect(config).unwrap();
        bncs.logon("gwtestuser", "secret12").expect("logon after create against local d2-gateway");
        assert!(!bncs.take_email_request(), "local d2-gateway never prompts SID_SETEMAIL");
        drop(bncs);

        drop(child.stdin.take());
        let status = child.wait().expect("wait gateway");
        assert!(status.success(), "gateway exit status: {status}");
        let _ = std::fs::remove_dir_all(&db_dir);
    }

    #[test]
    fn account_brand_widens_login_panel_to_account_panel_and_leaves_plain_brand_unchanged() {
        let mut stage = bare_login("realm.test");
        assert!(stage.account_brand().panel.is_none());
        stage.form = stage.form.with_brand(FrontendBrand::default().with_panel(Panel::login()));
        assert_eq!(stage.account_brand().panel, Some(Panel::account()));
    }
}
