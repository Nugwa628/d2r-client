//! tcpip-ui: the worker of the TCP/IP game (no realm). It answers the same [`Cmd`]s and [`Reply`]s as the
//! realm worker for the commands the TCP/IP character select sends: [`Cmd::HostTcpip`] (Play or Host),
//! [`Cmd::JoinTcpip`] (Join), [`Cmd::GameEnded`] and [`Cmd::Quit`].
//!
//! - Host: a `host` command on the client's warm d2-server ([`crate::realm_ui::tcpip::server`], `serve-control`,
//!   started with the worker, so the data is read before the first click); the window joins it on loopback. Private
//!   Play has one seat, so the game ends when the player leaves; the process stays warm for the next game.
//!   tcpip-warm-server 1212: the game's end waits for the client's last save (0x06), then for the server's `player
//!   left` of the character (its leave save went out), then ends the game gently (`stop-host` for a public game).
//! - Join: the typed address is probed in the selected mode. The game negotiates again on its own connection.
//! - Both: the character's local save goes up with the join and every save the server returns is written over the
//!   local file (`crate::open_game`). After the game the roster is read again from the files.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use d2_bnet::session::GameTicket;
use d2_gs::open_game::{D2R_UPLOAD_LIMIT, OPEN_GAME_ID, UPLOAD_LIMIT};

use super::game_return::{Game, GameReturns};
use super::{Cmd, GameGeneration, JoinedGame, Reply, ReturnTo, ReturnedGame, Worker};
use crate::open_game::{self as open, OpenGame, SaveSink, SinkReport};
use crate::realm_ui::offline_roster::{self, LocalCharacter};
use crate::realm_ui::refusals;
use crate::realm_ui::tcpip::control::{GameSpec, NativeCreator};
use crate::realm_ui::tcpip::{self as tcpip, HostChoice};
use crate::mods::{devtools, theorycrafter};
use crate::realm_ui::tcpip::server::{self, HostSpec, ServerConfig, Spawner, StopOutcome, StopPlan, Waiting, Warm};

/// How long the worker waits for the leave save after the game ended (the network thread drains for 10 s).
const SAVE_WAIT: Duration = Duration::from_secs(15);
/// Then for the server's `player left` of the character (its leave save was handed to the connection before it).
const DEPART_WAIT: Duration = Duration::from_secs(10);
/// The client's end: `shutdown`, then `bye` and the exit.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(25);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Where the roster comes from (the tests give a folder).
#[derive(Clone, Debug)]
pub(in crate::realm_ui) enum Saves {
    Nearby,
    #[cfg_attr(not(test), allow(dead_code))]
    In(Vec<PathBuf>),
}

impl Saves {
    // The initial classic listing and unchanged peers on a clean return can
    // use verified snapshots. The selected hero still requires a Leave receipt.
    pub(in crate::realm_ui) fn entry(&self) -> (Vec<LocalCharacter>, Vec<super::Look>) {
        #[cfg(d2r_world_host)]
        if !crate::ruleset::d2r() {
            let dirs = match self {
                Self::Nearby => None,
                Self::In(dirs) => Some(dirs.as_slice()),
            };
            return offline_roster::classic_entry(dirs)
                .into_iter()
                .map(|(save, head)| {
                    let preview = match head {
                        Some(head) => looks::entry_look(&save, &head),
                        None => looks::look(&save),
                    };
                    (save, preview)
                })
                .unzip();
        }
        let saves = self.read();
        let looks = local_looks(&saves);
        (saves, looks)
    }

    fn read(&self) -> Vec<LocalCharacter> {
        match self {
            Self::Nearby => offline_roster::nearby_saves(),
            Self::In(dirs) => offline_roster::saves_in(dirs.clone()),
        }
    }

    fn duplicate_paths(&self, name: &str) -> Vec<PathBuf> {
        match self {
            Self::Nearby => offline_roster::nearby_duplicate_paths(name),
            Self::In(dirs) => offline_roster::duplicate_paths_in(dirs.clone(), name),
        }
    }

    fn primary_classic_dir(&self) -> Result<PathBuf, String> {
        match self {
            Self::Nearby => Ok(offline_roster::create_scan::executable_dir()?.join(offline_roster::CLASSIC_DIR)),
            Self::In(dirs) => dirs
                .first()
                .cloned()
                .ok_or_else(|| "No 1.14d save directory configured.".into()),
        }
    }
}

impl Worker {
    /// tcpip-ui: the TCP/IP game's worker. It sends the local roster at once.
    pub(in crate::realm_ui) fn tcpip(config: ServerConfig, saves: Saves) -> Self {
        let (commands, cmd_rx) = mpsc::channel();
        let (reply_tx, replies) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("tcpip worker".into())
            .spawn(move || {
                let warm = Warm::new(Spawner(config.clone()), config.ready_timeout);
                run(Tcpip { warm, saves, listed: Vec::new(), returns: GameReturns::default(), game: None }, cmd_rx, reply_tx)
            })
            .ok();
        Self { commands, replies, thread }
    }
}

/// A game on the warm server: its id, how it stops and the character that plays it.
struct HostedRun {
    id: String,
    plan: StopPlan,
    character: String,
}

/// The game handed to the window: its save sink and, when hosted, its game on the warm server.
struct OpenRun {
    sink: Arc<SaveSink>,
    selected: LocalCharacter,
    hosted: Option<HostedRun>,
    edited: Option<EditedRun>,
}

/// A game in which the theorycrafter mod can change things: its number and the digest of the save it started with.
struct EditedRun {
    number: u64,
    start: String,
}

struct Tcpip<L: server::Launch = Spawner> {
    warm: Warm<L>,
    saves: Saves,
    // The UI sends only a name. Keep the exact rows it was given across Host and Join rescans.
    listed: Vec<LocalCharacter>,
    returns: GameReturns,
    game: Option<OpenRun>,
}

#[path = "worker_tcpip/create.rs"]
mod create;

#[path = "worker_tcpip/looks.rs"]
mod looks;

/// One stage hero for every listed save, in row order, including empty equipment previews.
pub(in crate::realm_ui) fn local_looks(saves: &[LocalCharacter]) -> Vec<super::Look> {
    saves.iter().map(looks::look).collect()
}

// Never attach a checkpoint, a partial transfer or a failed join to a roster.
// Check after host accounting, which can add a missing-save error.
fn final_save(started: bool, report: &SinkReport) -> bool {
    started
        && report.ended
        && report.after_leave > 0
        && report.written >= report.after_leave
        && report.join_failed.is_none()
        && report.errors.is_empty()
}

fn same_character(selected: &LocalCharacter, listed: &LocalCharacter) -> bool {
    !selected.path.as_os_str().is_empty()
        && selected.path == listed.path
        && selected.row.name == listed.row.name
        && selected.row.class == listed.row.class
        && selected.native_edition == listed.native_edition
        // A new local hero may reuse the previous path, name and class.
        // Only carry the old appearance across a confirmed native identity.
        && (selected.native_edition.is_none()
            || (selected.native_birth.is_some() && selected.native_birth == listed.native_birth))
        && selected.row.expansion == listed.row.expansion
        && selected.row.hardcore == listed.row.hardcore
        && selected.row.ladder == listed.row.ladder
}

fn returned_looks(saves: &[LocalCharacter], finished: Option<&OpenRun>) -> Vec<super::Look> {
    saves
        .iter()
        .map(
            |save| match finished.filter(|run| same_character(&run.selected, save)) {
                Some(run) => looks::returned_look(save, &run.sink),
                None => looks::look(save),
            },
        )
        .collect()
}

/// The rows of the roster with the highest difficulty each may enter.
fn rows(saves: &[LocalCharacter]) -> Vec<(d2r_ui::frontend::CharacterRow, u8)> {
    saves.iter().map(|c| (c.row.clone(), c.max_difficulty())).collect()
}

/// An authored English failure (no installed key names it) as the window's notice.
fn failure(text: impl Into<String>) -> Reply {
    Reply::Error(text.into())
}

/// A native handshake refusal has no classic localization key. Keep the specific reason visible.
fn connection_notice(d2r: bool, detail: &str) -> String {
    if d2r {
        format!("Could not join the 3.4 TCP/IP game. {detail}")
    } else {
        refusals::encode("strcantconnectserver", &[], detail)
    }
}

fn check_upload_size(d2r: bool, name: &str, size: usize) -> Result<(), String> {
    let limit = if d2r { D2R_UPLOAD_LIMIT as usize } else { UPLOAD_LIMIT as usize };
    if size >= limit {
        return Err(format!("{name}'s save has {size} bytes; an open game takes saves below {limit} bytes."));
    }
    Ok(())
}

/// Format a duplicate offline character error with the exact character name and colliding `.d2s` paths.
pub(super) fn duplicate_name_error(name: &str, paths: &[PathBuf]) -> String {
    let message = if paths.is_empty() {
        format!("Duplicate offline character name \"{name}\". Resolve the duplicates and refresh the list.")
    } else {
        let joined: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        format!(
            "Duplicate offline character name \"{name}\" in: {}. Resolve the duplicates and refresh the list.",
            joined.join(" and ")
        )
    };
    eprintln!("tcpip-ui: {message}");
    message
}

/// The native TCP/IP host admits editions 1 (Classic), 2 (Expansion) and 3 (Reign of the Warlock).
/// Verify identity, birth, and valid class/expansion pairing against the displayed roster before upload.
fn check_roster_admission(listed: &[LocalCharacter], c: &LocalCharacter) -> Result<(), String> {
    check_roster_admission_with_source(listed, c, None)
}

fn check_roster_admission_with_source(listed: &[LocalCharacter], c: &LocalCharacter, saves: Option<&Saves>) -> Result<(), String> {
    use d2_save::d2r::game_version::{CLASSIC, EXPANSION, WARLOCK};

    let Some(edition) = c.native_edition else { return Ok(()) };
    const CHANGED: &str = "The selected 3.4 character or edition changed. Refresh the character list.";
    let folded = c.row.name.to_lowercase();
    let matching: Vec<&LocalCharacter> = listed
        .iter()
        .filter(|old| old.row.name.to_lowercase() == folded)
        .collect();
    let Some(&old) = matching.first() else {
        return Err(CHANGED.into());
    };
    // The display scan retains a single winner without a birth on conflicts.
    // The strict creation scan can instead supply all competing rows.
    if c.native_birth.is_none() || old.native_birth.is_none() || matching.len() > 1 {
        let mut paths: Vec<PathBuf> = if matching.len() > 1 {
            matching.iter().map(|m| m.path.clone()).collect()
        } else {
            saves.map(|s| s.duplicate_paths(&c.row.name)).unwrap_or_default()
        };
        if paths.is_empty() && !c.path.as_os_str().is_empty() {
            paths.push(c.path.clone());
        }
        return Err(duplicate_name_error(&c.row.name, &paths));
    }
    if old.path != c.path
        || old.row.name != c.row.name
        || old.row.class != c.row.class
        || old.native_edition != c.native_edition
        || old.native_birth != c.native_birth
        || old.row.hardcore != c.row.hardcore
        || old.row.ladder != c.row.ladder
    {
        return Err(CHANGED.into());
    }
    let valid = match edition {
        CLASSIC => c.row.class <= 4 && !c.row.expansion,
        EXPANSION => c.row.class <= 6 && c.row.expansion,
        WARLOCK => c.row.class <= 7 && c.row.expansion,
        _ => false,
    };
    if !valid {
        return Err(format!(
            "Unsupported 3.4 save edition {edition} for class {}.",
            c.row.class
        ));
    }
    Ok(())
}

fn check_playable(c: &LocalCharacter, name: &str, difficulty: Option<u8>) -> Result<(), String> {
    // Hosting or joining with an edition-3 character enters a RotW game. A host
    // refuses a joiner from another edition, so this also keeps RotW games closed.
    if c.native_edition.is_some_and(|edition| !crate::ruleset::edition_available(edition)) {
        return Err(crate::ruleset::ROTW_UNAVAILABLE.into());
    }
    if c.row.hardcore && c.row.dead {
        // the server would refuse the join with 0xB4 0x15 (a dead hardcore character): its classic text, at once
        let key = d2_gs::system_error::system_error_key(d2_gs::system_error::code::DEAD_HARDCORE, c.row.expansion);
        return Err(refusals::encode(key, &[], &format!("{name} is a dead hardcore character")));
    }
    if difficulty.is_some_and(|d| d > c.max_difficulty()) {
        return Err("That difficulty is unavailable for the selected character.".into());
    }
    Ok(())
}

fn recheck_native(saves: &[LocalCharacter], c: &LocalCharacter, bytes: &[u8], difficulty: Option<u8>) -> Result<LocalCharacter, String> {
    // The complete upload was validated against the name, class and edition.
    // Reconcile birth, mode and current eligibility on those very same bytes.
    let actual = LocalCharacter::native(c.path.clone(), bytes).ok_or("Invalid 3.4 save header.")?;
    check_roster_admission(saves, &actual)?;
    check_playable(&actual, &c.row.name, difficulty)?;
    Ok(actual)
}

/// Recheck the file against the selected mode after reading it from the roster path.
#[cfg(test)]
pub(crate) fn choose(listed: &[LocalCharacter], saves: &[LocalCharacter], name: &str, difficulty: Option<u8>) -> Result<(LocalCharacter, Vec<u8>), String> {
    choose_inner(listed, saves, name, difficulty, None)
}

#[cfg(not(test))]
fn choose(listed: &[LocalCharacter], saves: &[LocalCharacter], name: &str, difficulty: Option<u8>) -> Result<(LocalCharacter, Vec<u8>), String> {
    choose_inner(listed, saves, name, difficulty, None)
}

fn choose_with_source(listed: &[LocalCharacter], source: &Saves, name: &str, difficulty: Option<u8>) -> Result<(LocalCharacter, Vec<u8>), String> {
    let saves = source.read();
    choose_inner(listed, &saves, name, difficulty, Some(source))
}

fn choose_inner(listed: &[LocalCharacter], saves: &[LocalCharacter], name: &str, difficulty: Option<u8>, source: Option<&Saves>) -> Result<(LocalCharacter, Vec<u8>), String> {
    let c = saves.iter().find(|c| c.row.name.eq_ignore_ascii_case(name)).ok_or_else(|| format!("{name} has no save file here any more."))?;
    check_roster_admission_with_source(listed, c, source)?;
    check_playable(c, name, difficulty)?;
    // A vanished executable-side slot must not silently select a namesake
    // from the working directory. The player can accept it by refreshing.
    if c.native_edition.is_none() && !listed.iter().any(|old| same_character(old, c)) {
        return Err("The selected local character changed. Refresh the character list.".into());
    }
    open::check_write_back_ready(&c.path)?;
    let bytes = offline_roster::create_scan::read_selected(&c.path)?;
    check_upload_size(crate::ruleset::d2r(), &c.row.name, bytes.len())?;
    open::validate_upload(&bytes, &c.row.name, c.row.class, c.native_edition)?;
    let selected = if c.native_edition.is_some() {
        recheck_native(saves, c, &bytes, difficulty)?
    } else {
        c.clone()
    };
    Ok((selected, bytes))
}

/// The hero that `save` holds, in the private game with this number.
fn hosted_hero(c: &LocalCharacter, save: &[u8], game: u64) -> theorycrafter::hub::Hosted {
    use d2_save::layout::head::{Header, Params, Reader};
    // The listed row of a classic hero is older than an edit.
    let level = match c.native_edition {
        Some(_) => None,
        None => Header::read(&mut Reader::new(save), &Params::default()).ok().map(|h| h.level),
    };
    theorycrafter::hub::Hosted {
        game,
        character: c.row.name.clone(),
        edition: c.native_edition.unwrap_or(theorycrafter::data::LEGACY),
        file: c.path.clone(),
        class: c.row.class,
        hardcore: c.row.hardcore,
        expansion: c.row.expansion,
        level: level.unwrap_or(c.row.level),
        birth: c.native_birth,
        save: Some(theorycrafter::digest(save)),
    }
}

/// Applies what the theorycrafter mod queued for this hero to its save file. After a failure the game starts with the
/// save as it was, if that is still the one in the file.
fn with_queued_edits(c: LocalCharacter, save: Vec<u8>) -> Result<(LocalCharacter, Vec<u8>), String> {
    let Some(edited) = theorycrafter::edited_save(&hosted_hero(&c, &save, crate::mods::NO_GAME), &save) else {
        return Ok((c, save));
    };
    match edited {
        Ok(edited) => with_edit(c, save, Ok(&edited.bytes.clone()), || edited.done()),
        Err(e) => with_edit(c, save, Err(&e), || {}),
    }
}

/// Puts the edited save in the place of `save`. `done` runs when it is there.
fn with_edit(c: LocalCharacter, save: Vec<u8>, edited: Result<&[u8], &str>, done: impl FnOnce()) -> Result<(LocalCharacter, Vec<u8>), String> {
    let install = |bytes: &[u8]| {
        check_upload_size(crate::ruleset::d2r(), &c.row.name, bytes.len())?;
        open::write_edited(&c.path, &save, bytes, &c.row.name, c.row.class, c.native_edition)
    };
    let Some(bytes) = installed(&c.path, &save, edited, install)? else { return Ok((c, save)) };
    done();
    let c = c.native_edition.and_then(|_| LocalCharacter::native(c.path.clone(), &bytes)).unwrap_or(c);
    Ok((c, bytes))
}

/// Puts the edited bytes into the save `file`, which held `save`, and returns them. `install` does that and returns the
/// backup. `None` when it failed and the file is still as it was.
fn installed(file: &std::path::Path, save: &[u8], edited: Result<&[u8], &str>, install: impl FnOnce(&[u8]) -> Result<PathBuf, String>) -> Result<Option<Vec<u8>>, String> {
    use crate::mods::clanker::chat::{Speaker, chat};
    let error = match edited.map_err(str::to_string).and_then(|bytes| Ok((bytes, install(bytes)?))) {
        Ok((bytes, backup)) => {
            eprintln!("theorycrafter: edited {}, backup {}", file.display(), backup.display());
            return Ok(Some(bytes.to_vec()));
        }
        Err(e) => e,
    };
    chat().line(Speaker::Problem, format!("The waiting changes were not applied: {error}"));
    // The game writes its saves over the file, so it must not start with anything older than that.
    match offline_roster::create_scan::read_selected(file) {
        Ok(now) if now == save => Ok(None),
        _ => Err("The save file changed while the waiting changes were applied. Refresh the character list.".into()),
    }
}

/// The mods of this client that have a part in the game server and are on.
fn server_mods() -> Vec<&'static str> {
    [(theorycrafter::hub::hub().enabled(), theorycrafter::MOD_ID), (devtools::link::link().enabled(), devtools::MOD_ID)].into_iter().filter(|m| m.0).map(|m| m.1).collect()
}

/// Recheck against the validated upload selected by choose(). The server makes
/// the final decision. A change to the roster can never turn an opt-out on.
fn host_spec(c: &LocalCharacter, difficulty: u8, choice: HostChoice, requested: bool) -> HostSpec {
    let classic = match c.native_edition {
        Some(edition) => edition == d2_save::d2r::game_version::CLASSIC,
        None => !c.row.expansion,
    };
    let native_creator = c.native_edition.map(|_| NativeCreator {
        name: c.row.name.clone(),
        terror_zones: !classic
            && requested
            && c.terror_difficulties().is_some_and(|d| d.get(usize::from(difficulty)) == Some(&true)),
    });
    HostSpec {
        bind: tcpip::bind(choice),
        seats: if choice.public { 8 } else { 1 },
        game: GameSpec {
            name: server::game_name(&c.row.name),
            difficulty,
            hardcore: c.row.hardcore,
            classic,
            edition: c.native_edition,
            native_creator,
        },
    }
}

impl<L: server::Launch> Tcpip<L> {
    fn characters(&mut self, tx: &Sender<Reply>) {
        let (listed, looks) = self.saves.entry();
        self.publish_characters(listed, looks, tx);
    }

    fn publish_characters(&mut self, listed: Vec<LocalCharacter>, looks: Vec<super::Look>, tx: &Sender<Reply>) {
        self.listed = listed;
        let _ = tx.send(Reply::Looks(looks));
        let _ = tx.send(Reply::Characters(rows(&self.listed)));
    }

    /// Hands the open game at `address` to the window.
    fn hand_over(&mut self, game: Game, c: &LocalCharacter, save: Vec<u8>, address: std::net::SocketAddrV4, hosted: Option<HostedRun>, policy: d2_mod::SessionPolicy) -> Reply {
        let sink = SaveSink::for_upload(c.path.clone(), &save);
        sink.set_session_policy(policy);
        let name = c.row.name.clone();
        open::offer(OpenGame { address: *address.ip(), port: address.port(), character: name.clone(), save: Arc::new(save), sink: sink.clone() });
        let generation = self.returns.handoff(game);
        self.game = Some(OpenRun { sink, selected: c.clone(), hosted, edited: None });
        let ticket = GameTicket {
            address: *address.ip(),
            port: address.port(),
            game_hash: 0,
            game_token: OPEN_GAME_ID,
            game_name: String::new(),
            character: Some((name, c.row.class)),
        };
        Reply::Joined(JoinedGame { generation, destination: ReturnTo::CharacterSelect, ticket, timing: None,
            #[cfg(d2r_world_host)]
            direct_named_join: false,
        })
    }

    fn host(&mut self, character: &str, difficulty: u8, choice: HostChoice, terror_zones: bool, tx: &Sender<Reply>) -> Reply {
        let editable = theorycrafter::hub::hub().enabled() && !choice.public;
        self.host_edited(character, difficulty, choice, terror_zones, tx, editable.then_some(with_queued_edits))
    }

    /// [`Self::host`] with what changes the save before the game gets it, when it may be changed.
    fn host_edited(
        &mut self, character: &str, difficulty: u8, choice: HostChoice, terror_zones: bool, tx: &Sender<Reply>,
        edit: Option<impl FnOnce(LocalCharacter, Vec<u8>) -> Result<(LocalCharacter, Vec<u8>), String>>,
    ) -> Reply {
        let (mut c, mut save) = match choose_with_source(&self.listed, &self.saves, character, Some(difficulty)) {
            Ok(x) => x,
            Err(e) => return failure(e),
        };
        let editable = edit.is_some();
        // Nothing is edited while a game can still write the save.
        let Some(game) = self.returns.reserve(ReturnTo::CharacterSelect) else { return failure("A game is still running.") };
        if let Some(edit) = edit {
            (c, save) = match edit(c, save) {
                Ok(x) => x,
                Err(e) => return failure(e),
            };
        }
        self.warm.use_mods(server_mods(), SHUTDOWN_WAIT);
        let spec = host_spec(&c, difficulty, choice, terror_zones);
        let mut status = |w: Waiting| {
            let text = match w {
                Waiting::Loading(t) => format!("The game server is loading its data ({} s)", t.as_secs()),
                Waiting::Hosting if choice.public => format!("Starting the game on port {}", choice.port),
                Waiting::Hosting => "Starting the local game".into(),
            };
            let _ = tx.send(Reply::Status(text));
        };
        let started = std::time::Instant::now();
        let hosted = match self.warm.host(&spec, &mut status) {
            Ok(h) => h,
            Err(e) => return failure(e.message()),
        };
        let Some(port) = hosted.addr.parse::<std::net::SocketAddrV4>().ok().map(|a| a.port()) else {
            self.warm.stop_host(&hosted.id, StopPlan::PUBLIC);
            return failure(format!("The game server listens on {}, not an IPv4 address.", hosted.addr));
        };
        eprintln!("tcpip-ui: game {} listening on {} after {} ms", hosted.id, hosted.addr, started.elapsed().as_millis());
        let plan = if choice.public { StopPlan::PUBLIC } else { StopPlan::PRIVATE };
        let local = std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, port);
        let run = HostedRun { id: hosted.id, plan, character: c.row.name.clone() };
        // Before the window gets the game: it remembers which one it shows.
        let number = crate::mods::set_private_game(!choice.public);
        let edited = editable.then(|| EditedRun { number, start: theorycrafter::digest(&save) });
        if editable {
            theorycrafter::hub::hub().set_hosted(Some(hosted_hero(&c, &save, number)));
        }
        let policy = if choice.public { d2_mod::SessionPolicy::LanHost } else { d2_mod::SessionPolicy::SinglePlayer };
        let reply = self.hand_over(game, &c, save, local, Some(run), policy);
        if let Some(run) = &mut self.game {
            run.edited = edited;
        }
        reply
    }

    fn join(&mut self, character: &str, address: &str) -> Reply {
        let target = match tcpip::parse_address(address) {
            Ok(a) => a,
            Err(e) => return failure(e.message()),
        };
        let (c, save) = match choose_with_source(&self.listed, &self.saves, character, None) {
            Ok(x) => x,
            Err(e) => return failure(e),
        };
        let resolved = match target.resolve() {
            Ok(a) => a,
            // the layout's own text: "Unable to connect to the server" (`@strcantconnectserver`)
            Err(e) => return failure(refusals::encode("strcantconnectserver", &[], &format!("{} was not found: {e}", target.host))),
        };
        let address = std::net::SocketAddr::V4(resolved);
        let d2r = crate::ruleset::d2r();
        let proof_cfg = crate::realm_proof::active_tcpip_config();
        // This is a separate socket. Only the subsequent game logon can publish capabilities.
        if d2r {
            let installed_mods = crate::mods::installed_mod_entries();
            match crate::realm_proof::probe_open_d2r_with_mods(
                address,
                PROBE_TIMEOUT,
                crate::ruleset::game_profile(),
                &installed_mods,
                proof_cfg.as_deref(),
            ) {
                Ok(_) => {}
                Err(d2_gs::d2r::ModNegotiationError::Rejected(reject)) => {
                    let notice = crate::wire::mod_protocol::format_mod_reject(&reject);
                    eprintln!("tcpip-ui: mod handshake rejected by {resolved}: {notice}");
                    return failure(notice);
                }
                Err(d2_gs::d2r::ModNegotiationError::Io(e)) => {
                    eprintln!("tcpip-ui: probe of {resolved} failed: {e}");
                    return failure(connection_notice(true, &e.to_string()));
                }
            }
        } else if let Err(e) =
            crate::realm_proof::probe_open_classic(address, PROBE_TIMEOUT, proof_cfg.as_deref())
        {
            eprintln!("tcpip-ui: probe of {resolved} failed: {e}");
            let detail = format!("No game server answered at {resolved}: {e}");
            return failure(connection_notice(false, &detail));
        }
        let Some(game) = self.returns.reserve(ReturnTo::CharacterSelect) else { return failure("A game is still running.") };
        self.hand_over(game, &c, save, resolved, None, d2_mod::SessionPolicy::ServerManaged)
    }

    fn delete_character(&mut self, name: &str, tx: &Sender<Reply>) {
        if self.game.is_some() || self.returns.active() {
            let _ = tx.send(failure("Cannot delete a character while a game is running."));
            return;
        }
        let Some(c) = self.listed.iter().find(|c| c.row.name.eq_ignore_ascii_case(name)).cloned() else {
            let _ = tx.send(failure(format!("{name} is no longer in the character list.")));
            return;
        };
        if !offline_roster::plain_save_path(&c.path) {
            let _ = tx.send(failure(format!("Refused to delete {}: unsafe save path.", c.row.name)));
            return;
        }
        if let Err(err) = open::delete_local_save(&c.path) {
            eprintln!("tcpip-ui: delete {:?} ({}) failed: {err}", c.row.name, c.path.display());
            let _ = tx.send(failure(err));
            return;
        }
        theorycrafter::hub::hub().deleted(&c.path);
        eprintln!("tcpip-ui: deleted character {:?} ({})", c.row.name, c.path.display());
        let listed = self.saves.read();
        let looks = local_looks(&listed);
        self.publish_characters(listed, looks, tx);
    }

    fn convert_character(&mut self, name: &str, tx: &Sender<Reply>) {
        use d2_save::d2r::game_version::{CLASSIC, EXPANSION, WARLOCK};

        if self.game.is_some() || self.returns.active() {
            let _ = tx.send(failure("Cannot convert a character while a game is running."));
            return;
        }
        if !crate::ruleset::d2r() {
            let _ = tx.send(failure("Edition conversion is only available in 3.4 (--d2r) TCP/IP mode."));
            return;
        }
        let fresh = self.saves.read();
        let Some(c) = fresh.iter().find(|c| c.row.name.eq_ignore_ascii_case(name)) else {
            let _ = tx.send(failure(format!("{name} has no save file here any more.")));
            return;
        };
        let Some(old) = self.listed.iter().find(|o| o.row.name.eq_ignore_ascii_case(name)) else {
            let _ = tx.send(failure("The selected 3.4 character changed. Refresh the character list."));
            return;
        };
        if c.native_birth.is_none() || old.native_birth.is_none() {
            let paths = self.saves.duplicate_paths(&c.row.name);
            let _ = tx.send(failure(duplicate_name_error(&c.row.name, &paths)));
            return;
        }
        if !same_character(old, c) || old.native_birth != c.native_birth {
            let _ = tx.send(failure("The selected 3.4 character or edition changed. Refresh the character list."));
            return;
        }
        let (target_edition, result) = match c.native_edition {
            Some(CLASSIC) => (EXPANSION, open::convert_edition1_file(&c.path, &c.row.name, c.row.class)),
            Some(EXPANSION) if !crate::ruleset::edition_available(WARLOCK) => {
                let _ = tx.send(failure(crate::ruleset::ROTW_UNAVAILABLE));
                return;
            }
            Some(EXPANSION) => (WARLOCK, open::convert_edition2_file(&c.path, &c.row.name, c.row.class)),
            Some(WARLOCK) => {
                let _ = tx.send(failure(format!("{} is already a Reign of the Warlock save (edition {WARLOCK}).", c.row.name)));
                return;
            }
            Some(other) => {
                let _ = tx.send(failure(format!("Converting edition {other} saves is not supported.")));
                return;
            }
            None => {
                let _ = tx.send(failure("Selected save is not a 3.4 v105 character."));
                return;
            }
        };
        match result {
            Ok(backup) => {
                eprintln!(
                    "tcpip-ui: converted {:?} ({}) from edition {:?} to edition {} (backup: {})",
                    c.row.name,
                    c.path.display(),
                    c.native_edition,
                    target_edition,
                    backup.display()
                );
                let listed = self.saves.read();
                let looks = local_looks(&listed);
                self.publish_characters(listed, looks, tx);
            }
            Err(err) => {
                eprintln!("tcpip-ui: convert {:?} ({}) failed: {err}", c.row.name, c.path.display());
                let _ = tx.send(failure(err));
            }
        }
    }

    fn create_classic_character(&mut self, new_char: &d2r_ui::frontend::character_create::NewCharacter, tx: &Sender<Reply>) {
        if self.game.is_some() || self.returns.active() {
            let _ = tx.send(failure("Cannot create a character while a game is running."));
            return;
        }
        if crate::ruleset::d2r() {
            let _ = tx.send(failure("Use the 3.4 character creation flow in --d2r mode."));
            return;
        }
        let result = (|| -> Result<PathBuf, String> {
            d2r_ui::frontend::character_create::validate_character_name(&new_char.name)
                .map_err(str::to_string)?;
            if crate::warlock_writer::reserved_device_stem(&new_char.name) {
                return Err("That character name is a reserved Windows device name.".into());
            }
            if new_char.ladder {
                return Err("Offline characters cannot be Ladder.".into());
            }
            if new_char.class > 6 {
                return Err("Warlock requires 3.4 (--d2r) TCP/IP mode.".into());
            }
            if matches!(new_char.class, 5 | 6) && !new_char.expansion {
                return Err("Druid and Assassin require Expansion.".into());
            }
            let existing = self.saves.read();
            let folded = new_char.name.to_lowercase();
            if self.listed.iter().chain(&existing).any(|c| c.row.name.to_lowercase() == folded) {
                return Err(format!("A character named \"{}\" already exists.", new_char.name));
            }
            let dir = self.saves.primary_classic_dir()?;
            let bytes = build_classic_starter(new_char)?;
            open::write_new_classic_save(&dir, &new_char.name, &bytes)
        })();
        match result {
            Ok(path) => {
                eprintln!(
                    "tcpip-ui: created 1.14d character {:?} (class {}, expansion={}) at {}",
                    new_char.name,
                    new_char.class,
                    new_char.expansion,
                    path.display()
                );
                let listed = self.saves.read();
                let looks = local_looks(&listed);
                self.publish_characters(listed, looks, tx);
            }
            Err(err) => {
                eprintln!("tcpip-ui: create 1.14d character {:?} failed: {err}", new_char.name);
                let _ = tx.send(failure(err));
            }
        }
    }

    /// The window's game ended: the leave save, the server's stop, the fresh roster, then any failure.
    fn game_ended(&mut self, generation: GameGeneration, tx: &Sender<Reply>) {
        let Some(game) = self.returns.take(generation) else { return };
        // The generation check above consumes the one handoff owning this sink.
        // Its evidence travels only inside the matching fenced return.
        let (notices, finished) = self.finish();
        let scan = looks::ReturnScan::new(&self.saves, finished.as_ref());
        if let Ok((restored, rows)) = game.restored(Ok::<_, ()>(Some(rows(scan.saves())))) {
            let (saves, looks) = scan.resolve(&self.listed);
            self.listed = saves;
            let _ = tx.send(Reply::GameReturned(ReturnedGame { restored, looks, online_editions: Vec::new(), rows }));
        }
        for n in notices {
            let _ = tx.send(Reply::Error(n));
        }
    }

    /// Ends the open game: waits for its save (the client's 0x06, then the server's `player left`), retires its sink
    /// and ends the hosted game gently; the warm server stays. Only a clean leave
    /// keeps the retired sink long enough to verify the selected row on rescan.
    fn finish(&mut self) -> (Vec<String>, Option<OpenRun>) {
        let Some(mut run) = self.game.take() else { return (Vec::new(), None) };
        crate::mods::set_private_game(false);
        let edited = run.edited.take();
        if edited.is_some() {
            theorycrafter::hub::hub().set_hosted(None);
        }
        // a game the window never started has no save to wait for and no player in its server
        let started = !open::is_pending(&run.sink);
        let mut report = if started { run.sink.wait_ended(SAVE_WAIT) } else { run.sink.report() };
        let untaken = open::retire(&run.sink);
        eprintln!("tcpip-ui: game over: {} saves written ({} after the leave), ended {}, errors {:?}", report.written, report.after_leave, report.ended, report.errors);
        let mut host_ok = true;
        if let Some(h) = run.hosted.take() {
            let joined = started && report.join_failed.is_none();
            if joined {
                let departure = self.warm.wait_departed(&h.id, &h.character, DEPART_WAIT);
                eprintln!("tcpip-ui: game {}: the server saw {} leave: {departure:?}", h.id, h.character);
            }
            let plan = if joined { h.plan } else { StopPlan { natural: Duration::ZERO, ..h.plan } };
            let outcome = self.warm.stop_host(&h.id, plan);
            eprintln!("tcpip-ui: game {} end: {outcome:?}", h.id);
            host_ok = matches!(outcome, StopOutcome::Ended(_) | StopOutcome::Stopped(_));
            if outcome == StopOutcome::Killed {
                eprintln!("tcpip-ui: the game did not end after stop-host; the server was killed (players still in it lose what they did since their last save) and starts again");
            }
            // The public listener can save a guest with the same name even
            // when our own ticket never joined. Only compare local sessions.
            if joined && let Some(g) = self.warm.game().filter(|g| g.id == h.id) {
                let sent = g.local_sends(&h.character, report.written as usize);
                eprintln!("tcpip-ui: game {}: the server sent {} {sent} saves {:?}, the client wrote {}", h.id, h.character, g.saves, report.written);
                if sent > report.written as usize && report.errors.is_empty() {
                    report.errors.push(format!("The server sent {sent} saves for {} and the client wrote {}.", h.character, report.written));
                }
            }
        }
        let complete = host_ok && final_save(started, &report);
        // Waiting changes know the items as the hero left them. A save from before that can have others in their places.
        // `complete` alone is not enough: a classic checkpoint may have ended after the leave, or the exit never came.
        if let Some(EditedRun { number, start }) = edited {
            // Nobody played a game that the window never took.
            let left = if untaken { Some(start) } else { run.sink.final_image().filter(|_| complete).map(|save| theorycrafter::digest(&save)) };
            if let Some(save) = left {
                theorycrafter::hub::hub().saved(number, &save);
            }
        }
        let notices = notices(&report, run.selected.row.expansion);
        (notices, complete.then_some(run))
    }
}

/// The failures of an ended game in the user's words: a refused join in the classic game text of its 0xB4 code.
fn notices(report: &SinkReport, expansion: bool) -> Vec<String> {
    let mut out = Vec::new();
    match &report.join_failed {
        Some((Some(code), text)) => out.push(refusals::encode(d2_gs::system_error::system_error_key(*code, expansion), &[], text)),
        Some((None, text)) => out.push(connection_notice(crate::ruleset::d2r(), text)),
        None => {}
    }
    if !report.errors.is_empty() {
        out.push(format!("The character's save was not fully written back: {}", report.errors.join("; ")));
    }
    out
}

/// Build an initialized level-1 1.14d v96 character save from installed `charstats.txt` and base item tables,
/// then verify full round-trip parse via `d2_save::character::read`.
fn build_classic_starter(new_char: &d2r_ui::frontend::character_create::NewCharacter) -> Result<Vec<u8>, String> {
    use d2_items::d2r_item_codec::D2rItemData;
    use d2_items::item_codec::{
        Extended, F_COMPACT, F_IDENTIFIED, F_JUSTSAVED, F_NEW, F_STARTER, Item, MODE_BELT, MODE_EQUIP,
        MODE_STORED, NormalData, Quality, Stat,
    };
    use d2_save::SaveFormat;
    use d2_save::character::{Character, ClassicData, Golem, Header, Items, Mercenary, SavedItem};
    use d2_save::layout::char_stats::{CharStat, CharStats};
    use d2_save::layout::head::{PlayerIntro, QuestRecord, Quests, SkillKey, SkillSelection, WaypointRecord, Waypoints};
    use d2_tables::{SaveTables, TxtSaveTables, table::Table};
    use std::time::{SystemTime, UNIX_EPOCH};

    const SINGLE_SKILL: u32 = 107;

    let files = d2r_assets::gamefiles::active()
        .ok_or_else(|| "Installed game files are required to create a 1.14d character.".to_owned())?;
    let read_table = |path: &str| -> Result<Table, String> {
        let raw = files.read(path).map_err(|e| format!("Cannot read {path}: {e}"))?;
        let bytes = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
        Ok(Table::parse(path, bytes))
    };
    let charstats = read_table("data/global/excel/charstats.txt")?;
    let skills = read_table("data/global/excel/skills.txt")?;
    let types = read_table("data/global/excel/itemtypes.txt")?;
    let weapons = read_table("data/global/excel/weapons.txt")?;
    let armor = read_table("data/global/excel/armor.txt")?;
    let misc = read_table("data/global/excel/misc.txt")?;
    let bodylocs = read_table("data/global/excel/bodylocs.txt")?;
    let isc = match d2_tables::classic114::prepare() {
        d2_tables::classic114::Outcome::Set { path, .. } => {
            let raw = std::fs::read(&path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
            let bytes = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
            Table::parse("itemstatcost", bytes)
        }
        _ => read_table("data/global/excel/itemstatcost.txt")?,
    };
    let tables = TxtSaveTables::from_tables(&isc, &types, [&weapons, &armor, &misc]);

    let row = charstats
        .records()
        .get(usize::from(new_char.class))
        .copied()
        .ok_or_else(|| format!("Unknown character class {}.", new_char.class))?;
    let val = |col: &str| -> Result<u64, String> {
        charstats
            .get(row, col)
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("Invalid charstats.{col}"))
    };
    let strength = val("str")?;
    let energy = val("int")?;
    let dexterity = val("dex")?;
    let vitality = val("vit")?;
    let hp_add = val("hpadd")?;
    let stamina = val("stamina")?;
    let hp = (vitality + hp_add) << 8;
    let mp = energy << 8;
    let sp = stamina << 8;
    let stat_values = [strength, energy, dexterity, vitality, 0, 0, hp, hp, mp, mp, sp, sp, 1, 0, 0, 0];

    let start_skill_name = charstats.get(row, "StartSkill").trim();
    let start_skill: u16 = if start_skill_name.is_empty() || start_skill_name == "0" {
        0
    } else {
        skills
            .records()
            .into_iter()
            .position(|r| skills.get(r, "skill").eq_ignore_ascii_case(start_skill_name))
            .map(|i| i as u16)
            .unwrap_or(0)
    };

    let body_loc_id = |code: &str| -> Option<u32> {
        let code = code.trim();
        if code.is_empty() {
            return None;
        }
        bodylocs
            .records()
            .into_iter()
            .position(|r| bodylocs.get(r, "Code").eq_ignore_ascii_case(code))
            .map(|i| i as u32)
    };

    let mut player_items = Vec::new();
    let mut belt_slot = 0u32;
    let mut inv_x = 0u32;
    let mut seed = d2_bnet::session::random_u32().max(1);
    let item_format = if new_char.expansion { 101 } else { 2 };

    for idx in 1..=10usize {
        let code_str = charstats.get(row, &format!("item{idx}")).trim();
        if code_str.is_empty() || code_str == "0" || code_str.len() > 4 {
            continue;
        }
        let count: usize = charstats
            .get(row, &format!("item{idx}count"))
            .trim()
            .parse()
            .unwrap_or(0);
        if count == 0 {
            continue;
        }
        let loc_str = charstats.get(row, &format!("item{idx}loc")).trim();
        let mut code = *b"    ";
        code[..code_str.len()].copy_from_slice(code_str.as_bytes());
        let Some(base) = tables.base(code) else { continue };

        let (table_ref, item_row) = if let Some(r) = weapons.records().into_iter().find(|r| weapons.get(r, "code") == code_str) {
            (&weapons, r)
        } else if let Some(r) = armor.records().into_iter().find(|r| armor.get(r, "code") == code_str) {
            (&armor, r)
        } else if let Some(r) = misc.records().into_iter().find(|r| misc.get(r, "code") == code_str) {
            (&misc, r)
        } else {
            continue;
        };
        if !new_char.expansion && table_ref.int(item_row, "version") >= 100 {
            continue;
        }
        let compact = table_ref.int(item_row, "compactsave") != 0;
        let autobelt = table_ref.int(item_row, "autobelt") != 0;
        let kind = table_ref.get(item_row, "type");
        let beltable = types
            .records()
            .into_iter()
            .find(|r| types.get(r, "Code") == kind)
            .is_some_and(|r| types.int(r, "Beltable") != 0);

        for _ in 0..count {
            let (mode, body_loc, x, y, page) = if let Some(bl) = body_loc_id(loc_str) {
                (MODE_EQUIP, bl, bl, 0, 0)
            } else if beltable && autobelt && belt_slot < 4 {
                let s = belt_slot;
                belt_slot += 1;
                (MODE_BELT, 0, s, 0, 0)
            } else {
                let x = inv_x;
                inv_x += 1;
                (MODE_STORED, 0, x, 0, 1)
            };
            let ext = if compact {
                None
            } else {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223).max(1);
                let dur = table_ref.int(item_row, "durability").clamp(0, 255);
                let nodur = table_ref.int(item_row, "nodurability") != 0;
                let defense = base.armor.then(|| table_ref.int(item_row, "minac").max(0));
                let (max_dur, cur_dur) = if base.armor || base.weapon {
                    if nodur || dur == 0 {
                        (Some(0), None)
                    } else {
                        (Some(dur), Some(dur))
                    }
                } else {
                    (None, None)
                };
                let quantity = base.stackable.then(|| {
                    let spawn = table_ref.int(item_row, "spawnstack");
                    let min_s = table_ref.int(item_row, "minstack");
                    let max_s = table_ref.int(item_row, "maxstack");
                    let q = if spawn > 0 { spawn } else if min_s > 0 { min_s } else { max_s.max(1) };
                    q.clamp(1, i64::from(u32::MAX)) as u32
                });
                // A complete item always carries its base stat list; 1.14d writes it even when empty (only the 0x1FF
                // terminator). D2R's weapons.txt leaves compactsave blank on the starter weapons, so they are complete
                // items for every class, and only the first item of a class with a StartSkill has a stat in it.
                let mut base = Vec::new();
                if idx == 1 && start_skill != 0 {
                    base.push(Stat {
                        id: SINGLE_SKILL,
                        param: u32::from(start_skill),
                        value: 1,
                    });
                }
                let lists = vec![base];
                Some(Extended {
                    n_socketed: 0,
                    seed,
                    ilvl: 1,
                    quality: Quality::Normal(NormalData::default()),
                    gfx: None,
                    auto_affix: None,
                    runeword: None,
                    defense,
                    max_dur,
                    cur_dur,
                    gold: None,
                    quantity,
                    sockets: None,
                    set_mask: None,
                    lists,
                })
            };
            let flags = F_IDENTIFIED | F_STARTER | F_NEW | F_JUSTSAVED | if ext.is_none() { F_COMPACT } else { 0 };
            player_items.push(SavedItem {
                item: Item {
                    flags,
                    format: item_format,
                    mode,
                    ground: None,
                    body_loc,
                    x,
                    y,
                    page,
                    code,
                    ear: None,
                    gold: None,
                    quest_diff: None,
                    name: None,
                    realm: None,
                    socketed: Vec::new(),
                    ext,
                },
                pad_bits: 0,
                d2r: D2rItemData::default(),
                socketed: Vec::new(),
            });
        }
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u32::try_from(d.as_secs()).ok())
        .unwrap_or(946_684_800);
    // Offline characters never carry the online Ladder flag.
    let status = u8::from(new_char.hardcore) * 0x04;
    let mut stats: Vec<CharStat> = stat_values
        .into_iter()
        .enumerate()
        .map(|(i, v)| CharStat {
            id: i as u16,
            param: Some(0),
            value: Some(v),
        })
        .collect();
    stats.push(CharStat {
        id: 511,
        ..Default::default()
    });

    let character = Character {
        header: Header {
            name: new_char.name.as_bytes().to_vec(),
            weapon_switch: 0,
            status,
            expansion: new_char.expansion,
            progression: 0,
            unk_26: 0,
            class: new_char.class,
            stats: 16,
            skills: 30,
            level: 1,
            create_time: now,
            last_time: now,
            play_time: 0,
            skill_keys: vec![SkillKey { skill: u16::MAX, key: 0 }; 16],
            selected_skills: [0u16, start_skill, 0, 0]
                .map(|skill| SkillSelection { skill, item_index: 0 })
                .to_vec(),
            component: vec![0xff; 16],
            comp_color: vec![0xff; 16],
            town: vec![0x80, 0, 0],
            map_seed: d2_bnet::session::random_u32(),
            merc: Mercenary::default(),
        },
        quests: Quests {
            version: 6,
            size: 298,
            records: vec![QuestRecord { words: vec![0; 48] }; 3],
        },
        waypoints: Waypoints {
            unk_02: 1,
            size: 80,
            records: vec![
                WaypointRecord {
                    history: vec![0x102, 1, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
                3
            ],
        },
        intro: PlayerIntro {
            size: 52,
            quest_intro: vec![vec![0; 8]; 3],
            npc_intro: vec![vec![0; 8]; 3],
        },
        stats: CharStats { stats, trailing: Vec::new(), pad_bits: 0 },
        skills: vec![0; 30],
        items: Items {
            player: player_items,
            corpses: Vec::new(),
            mercenary: new_char.expansion.then_some(None),
            golem: new_char.expansion.then_some(Golem { present: 0, item: None }),
        },
        trailing: Vec::new(),
        classic: ClassicData::default(),
        d2r: None,
    };

    let bytes = d2_save::character::write(&character, SaveFormat::Classic, &tables)
        .map_err(|e| format!("Failed to encode 1.14d starter save: {e}"))?;
    // Verify complete round-trip parse before writing to disk.
    let parsed = d2_save::character::read(&bytes, &tables)
        .map_err(|e| format!("1.14d starter save round-trip verification failed: {e}"))?;
    if parsed.name() != new_char.name || parsed.header.class != new_char.class {
        return Err("1.14d starter save identity verification mismatch.".into());
    }
    Ok(bytes)
}

/// The game process of a build without the embedded game (`d2r-client play`) cannot upload the save: only the
/// embedded game plays an open game.
const EMBEDDED: bool = cfg!(d2r_world_host);

fn run(mut t: Tcpip, rx: Receiver<Cmd>, tx: Sender<Reply>) {
    if matches!(&t.saves, Saves::Nearby) {
        offline_roster::create_scan::prepare_nearby();
    }
    t.characters(&tx);
    if EMBEDDED {
        // tcpip-warm-server: the data load starts with the window, before the first Play or Host
        t.warm.use_mods(server_mods(), SHUTDOWN_WAIT);
        t.warm.start();
    }
    let mut creator = create::Creator::default();
    creator.ready(&t, &tx);
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                t.warm.tick();
            }
            Ok(Cmd::HostTcpip { .. } | Cmd::JoinTcpip { .. }) if !EMBEDDED => {
                let _ = tx.send(failure("This build has no embedded game; a TCP/IP game needs it."));
            }
            Ok(Cmd::HostTcpip { character, difficulty, public, port, terror_zones }) => {
                let reply = t.host(&character, difficulty, HostChoice { public, port }, terror_zones, &tx);
                if matches!(reply, Reply::Joined(_)) {
                    creator.invalidate();
                }
                let _ = tx.send(reply);
            }
            Ok(Cmd::JoinTcpip { character, address }) => {
                let reply = t.join(&character, &address);
                if matches!(reply, Reply::Joined(_)) {
                    creator.invalidate();
                }
                let _ = tx.send(reply);
            }
            Ok(Cmd::GameEnded { generation, .. }) => {
                let active = t.returns.active();
                t.game_ended(generation, &tx);
                if active && !t.returns.active() {
                    creator.ready(&t, &tx);
                }
            }
            // the TCP/IP character select sends nothing else; a stray command must not leave the screen busy
            Ok(Cmd::CancelCreate | Cmd::ListGames | Cmd::GameDetails(_) | Cmd::Chat(_) | Cmd::JoinChannel(_) | Cmd::Friends | Cmd::Ladder { .. } | Cmd::Lobby(_) | Cmd::Email(_)) => {}
            Ok(Cmd::BackToCharacters) => {
                // A refresh in the live worker must never promote a checkpoint
                // or an unsuccessful Leave into an independent startup image.
                let listed = t.saves.read();
                let looks = local_looks(&listed);
                t.publish_characters(listed, looks, &tx);
                creator.ready(&t, &tx);
            }
            Ok(Cmd::RefreshWarlocks { generation }) => creator.refresh(&mut t, generation, &tx),
            Ok(Cmd::CreateWarlock { generation, profile, name, class, edition }) => {
                creator.submit(&mut t, generation, profile, name, class, edition, &tx);
            }
            Ok(Cmd::DeleteCharacter(name)) => {
                creator.invalidate();
                t.delete_character(&name, &tx);
                creator.ready(&t, &tx);
            }
            Ok(Cmd::ConvertCharacter(name)) => {
                creator.invalidate();
                t.convert_character(&name, &tx);
                creator.ready(&t, &tx);
            }
            Ok(Cmd::CreateCharacter(new_char)) => {
                t.create_classic_character(&new_char, &tx);
            }
            Ok(other) => {
                eprintln!("tcpip-ui: {other:?} has no TCP/IP meaning");
                let _ = tx.send(failure("Not available in a TCP/IP game."));
            }
        }
    }
    // the window closed with a game running: its save and the game's stop, then the warm server's shutdown
    for n in t.finish().0 {
        eprintln!("tcpip-ui: {n}");
    }
    let outcome = t.warm.shutdown(SHUTDOWN_WAIT);
    eprintln!("tcpip-ui: game server shutdown: {outcome:?}");
}

#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/realm_ui/_hook_worker_tcpip.rs"));

#[cfg(all(test, windows, feature = "world"))]
#[path = "worker_tcpip/nearby_tests.rs"]
mod nearby_tests;

#[cfg(all(test, windows, feature = "world"))]
#[path = "worker_tcpip/admission_tests.rs"]
mod admission_tests;

#[cfg(all(test, windows, feature = "world"))]
#[path = "worker_tcpip/guest_short.rs"]
mod guest_short;

#[cfg(test)]
#[path = "worker_tcpip_live.rs"]
mod live;

#[cfg(all(test, d2r_world_host))]
#[path = "worker_tcpip/edition_live.rs"]
mod edition_live;

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_ui::frontend::CharacterRow;

    fn character(name: &str, path: PathBuf, progression: u8) -> LocalCharacter {
        LocalCharacter { row: CharacterRow { name: name.into(), expansion: true, level: 10, ..Default::default() }, path, progression, native_edition: None, native_birth: None, baal: [false; 3] }
    }

    /// What a game starts with is written over the file later, so it must be what the file holds.
    #[test]
    fn a_failed_edit_never_starts_a_game_with_an_older_save() {
        let root = std::env::temp_dir().join(format!("d2r-failed-edit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("Mira.d2s");
        let start = |edited, install: &dyn Fn() -> Result<(), &'static str>| {
            std::fs::write(&file, b"old").unwrap();
            installed(&file, b"old", edited, |_| install().map(|()| file.clone()).map_err(str::to_string))
        };
        // Another program saved the hero, or deleted it.
        let newer = || { std::fs::write(&file, b"newer").unwrap(); Err("conflict") };
        assert!(start(Ok(b"edited"), &newer).unwrap_err().contains("save file changed"));
        assert_eq!(std::fs::read(&file).unwrap(), b"newer");
        assert!(start(Ok(b"edited"), &|| { std::fs::remove_file(&file).unwrap(); Err("conflict") }).is_err());
        // The disk is full, or the changes could not even be tried.
        assert_eq!(start(Ok(b"edited"), &|| Err("no space")).unwrap(), None);
        assert_eq!(start(Err("no tables"), &|| panic!("nothing to install")).unwrap(), None);
        assert_eq!(start(Ok(b"edited"), &|| Ok(())).unwrap().unwrap(), b"edited");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn without_rotw_only_edition_three_characters_cannot_host_or_join() {
        use d2_save::d2r::game_version::{CLASSIC, EXPANSION, WARLOCK};
        let with = |edition| LocalCharacter { native_edition: edition, ..character("Hero", PathBuf::new(), 0) };
        crate::ruleset::override_rotw_for_thread(Some(false));
        assert_eq!(check_playable(&with(Some(WARLOCK)), "Hero", None), Err(crate::ruleset::ROTW_UNAVAILABLE.into()));
        for edition in [None, Some(CLASSIC), Some(EXPANSION)] {
            assert_eq!(check_playable(&with(edition), "Hero", None), Ok(()), "{edition:?}");
        }
        crate::ruleset::override_rotw_for_thread(Some(true));
        assert_eq!(check_playable(&with(Some(WARLOCK)), "Hero", None), Ok(()));
        crate::ruleset::override_rotw_for_thread(None);
    }

    /// Every class's 1.14d starter encodes and decodes back on the installed tables: the starter weapons are complete
    /// items (D2R's weapons.txt leaves compactsave blank) and each carries exactly one base stat list, empty unless
    /// it is the first item of a class with a StartSkill (Sorceress, Necromancer).
    #[test]
    #[ignore = "reads the installed charstats.txt and item tables (D2R_GAME_FILES)"]
    fn classic_starters_of_every_class_encode_and_decode() {
        use d2_tables::{TxtSaveTables, table::Table};
        let files = d2r_assets::gamefiles::require();
        let read = |path: &str| {
            let raw = files.read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
            Table::parse(path, raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw))
        };
        let isc = match d2_tables::classic114::prepare() {
            d2_tables::classic114::Outcome::Set { path, .. } => {
                let raw = std::fs::read(&path).unwrap();
                Table::parse("itemstatcost", raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw))
            }
            _ => read("data/global/excel/itemstatcost.txt"),
        };
        let (types, weapons, armor, misc) = (
            read("data/global/excel/itemtypes.txt"),
            read("data/global/excel/weapons.txt"),
            read("data/global/excel/armor.txt"),
            read("data/global/excel/misc.txt"),
        );
        let tables = TxtSaveTables::from_tables(&isc, &types, [&weapons, &armor, &misc]);
        let mut built = 0;
        for class in 0..=6u8 {
            for expansion in [false, true] {
                if matches!(class, 5 | 6) && !expansion {
                    continue;
                }
                let name = format!("Starter{}{}", ["Ama", "Sor", "Nec", "Pal", "Bar", "Dru", "Asn"][usize::from(class)], if expansion { "X" } else { "C" });
                let new_char = d2r_ui::frontend::character_create::NewCharacter { name: name.clone(), class, hardcore: false, ladder: false, expansion, rotw: false };
                let bytes = build_classic_starter(&new_char).unwrap_or_else(|e| panic!("{name}: {e}"));
                let save = d2_save::character::read(&bytes, &tables).unwrap_or_else(|e| panic!("{name}: decode: {e}"));
                assert_eq!((save.name(), save.header.class, save.header.expansion), (name.clone(), class, expansion));
                assert!(!save.items.player.is_empty(), "{name}: no starter items");
                let complete: Vec<_> = save.items.player.iter().filter_map(|s| s.item.ext.as_ref().map(|e| (s.item.code_str(), e))).collect();
                assert!(!complete.is_empty(), "{name}: no complete starter item");
                for (code, ext) in &complete {
                    assert_eq!(ext.lists.len(), 1, "{name} {code}: stat lists {:?}", ext.lists);
                }
                let skill_stats = complete.iter().flat_map(|(_, e)| &e.lists[0]).filter(|s| s.id == 107).count();
                assert_eq!(skill_stats, usize::from(matches!(class, 1 | 2)), "{name}: StartSkill stats");
                built += 1;
            }
        }
        assert_eq!(built, 12);
    }

    #[test]
    fn terror_choice_host_spec_rechecks_the_upload_and_omits_classic() {
        let mut c = character("Skaël", PathBuf::new(), 15);
        for public in [false, true] {
            let choice = HostChoice { public, port: 4000 };
            c.native_edition = None;
            assert_eq!(host_spec(&c, 1, choice, true).game.native_creator, None);
            c.native_edition = Some(d2_save::d2r::game_version::WARLOCK);
            c.native_birth = Some(0);
            c.baal = [true, false, true];
            assert_eq!(looks::look(&c).native_terror, Some(c.baal));
            for (difficulty, requested, expected) in [(0, true, true), (0, false, false), (1, true, false), (2, true, true)] {
                let spec = host_spec(&c, difficulty, choice, requested);
                assert_eq!(spec.game.name, "Skal");
                let creator = spec.game.native_creator.unwrap();
                assert_eq!(creator.name, "Skaël");
                assert_eq!(creator.terror_zones, expected);
                assert_eq!(spec.seats, if public { 8 } else { 1 });
                assert_eq!(spec.bind, tcpip::bind(choice));
            }
            c.baal[2] = false;
            let spec = host_spec(&c, 2, choice, true);
            assert_eq!(spec.game.edition, Some(d2_save::d2r::game_version::WARLOCK));
            assert!(!spec.game.classic);
            assert!(!spec.game.native_creator.unwrap().terror_zones);
            // Edition 2 (Expansion) carries edition 2 and supports Terror Zones.
            c.native_edition = Some(d2_save::d2r::game_version::EXPANSION);
            c.baal = [true, false, true];
            let exp_spec = host_spec(&c, 2, choice, true);
            assert_eq!(exp_spec.game.edition, Some(d2_save::d2r::game_version::EXPANSION));
            assert!(!exp_spec.game.classic);
            assert!(exp_spec.game.native_creator.unwrap().terror_zones);
            // Edition 1 (Classic) carries edition 1, classic=true, and disables Terror Zones.
            c.native_edition = Some(d2_save::d2r::game_version::CLASSIC);
            c.row.expansion = false;
            let cls_spec = host_spec(&c, 0, choice, true);
            assert_eq!(cls_spec.game.edition, Some(d2_save::d2r::game_version::CLASSIC));
            assert!(cls_spec.game.classic);
            assert!(!cls_spec.game.native_creator.unwrap().terror_zones);
            c.row.expansion = true;
        }
    }

    #[test]
    fn only_a_clean_post_leave_report_can_supply_equipment() {
        let ok = || SinkReport { ended: true, written: 2, after_leave: 1, ..Default::default() };
        assert!(final_save(true, &ok()));
        assert!(!final_save(false, &ok()));
        for report in [
            SinkReport { ended: false, ..ok() },
            SinkReport { after_leave: 0, ..ok() },
            SinkReport { written: 0, ..ok() },
            SinkReport { join_failed: Some((None, "refused".into())), ..ok() },
            SinkReport { errors: vec!["missing save".into()], ..ok() },
        ] {
            assert!(!final_save(true, &report));
        }
    }

    #[test]
    fn native_return_appearance_requires_matching_birth() {
        let mut chosen = character("Hero", "one/Hero.d2s".into(), 0);
        chosen.native_edition = Some(3);
        assert!(!same_character(&chosen, &chosen));
        chosen.native_birth = Some(45);
        let mut current = chosen.clone();
        current.row.level += 1;
        current.progression += 1;
        assert!(same_character(&chosen, &current));
        current.native_birth = Some(77);
        assert!(!same_character(&chosen, &current));
        current.native_birth = None;
        assert!(!same_character(&chosen, &current));
    }

    #[test]
    fn returned_equipment_follows_exact_identity_across_progress() {
        let selected = character("Hero", "one/Hero.d2s".into(), 0);
        let mut current = selected.clone();
        current.progression += 1;
        current.row.level += 1;
        assert!(same_character(&selected, &current));
        for field in 0..7 {
            let mut other = current.clone();
            match field {
                0 => other.path = "two/Hero.d2s".into(),
                1 => other.row.name = "hero".into(),
                2 => other.row.class += 1,
                3 => other.native_edition = Some(3),
                4 => other.row.expansion = !other.row.expansion,
                5 => other.row.hardcore = !other.row.hardcore,
                _ => other.row.ladder = !other.row.ladder,
            }
            assert!(!same_character(&selected, &other));
        }
        let synthetic = character("Hero", PathBuf::new(), 0);
        assert!(!same_character(&synthetic, &synthetic));
    }

    #[test]
    fn the_save_must_exist_live_fit_and_allow_the_difficulty() {
        let dir = std::env::temp_dir().join(format!("tcpip-ui-choose-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("Small.d2s");
        std::fs::write(&small, vec![1u8; 900]).unwrap();
        let large = dir.join("Large.d2s");
        std::fs::write(&large, vec![1u8; UPLOAD_LIMIT as usize]).unwrap();
        let mut dead = character("Dead", small.clone(), 0);
        dead.row.hardcore = true;
        dead.row.dead = true;
        let saves = [character("Small", small.clone(), 5), character("Large", large, 0), dead];
        let (c, bytes) = choose(&saves, &saves, "small", Some(1)).unwrap();
        assert_eq!((c.row.name.as_str(), bytes.len()), ("Small", 900));
        assert!(choose(&saves, &saves, "Small", Some(2)).unwrap_err().contains("difficulty"));
        assert!(choose(&saves, &saves, "Large", None).unwrap_err().contains("below 8192"));
        assert!(choose(&saves, &saves, "Dead", None).unwrap_err().contains(d2_gs::system_error::system_error_key(d2_gs::system_error::code::DEAD_HARDCORE, saves[2].row.expansion)));
        assert!(choose(&saves, &saves, "Nobody", None).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_crash_leftover_stage_file_refuses_host_and_join_before_the_upload() {
        let dir = std::env::temp_dir().join(format!("tcpip-ui-leftover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Small.d2s");
        std::fs::write(&path, vec![1u8; 900]).unwrap();
        let saves = [character("Small", path.clone(), 5)];
        let bak = open::sibling(&path, "bak");
        for leftover in [open::sibling(&path, "tmp"), open::sibling(&bak, "tmp"), open::sibling(&bak, "prev")] {
            std::fs::write(&leftover, b"interrupted").unwrap();
            // Host passes a difficulty and join does not. Both refuse before reading the upload.
            for difficulty in [Some(0), None] {
                let error = choose(&saves, &saves, "Small", difficulty).unwrap_err();
                assert!(error.contains("interrupted save"), "{error}");
            }
            assert_eq!(std::fs::read(&leftover).unwrap(), b"interrupted");
            std::fs::remove_file(&leftover).unwrap();
        }
        let (c, bytes) = choose(&saves, &saves, "Small", Some(0)).unwrap();
        assert_eq!((c.row.name.as_str(), bytes.len()), ("Small", 900));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn native_host_and_join_refuse_substitution_during_the_rescan() {
        use d2_save::d2r::game_version::{EXPANSION, WARLOCK};

        let mut selected = character("Scout", "slot.d2s".into(), 5);
        selected.native_edition = Some(EXPANSION);
        selected.native_birth = Some(123);
        let mut other_edition = selected.clone();
        other_edition.native_edition = Some(WARLOCK);
        let mut other_slot = selected.clone();
        other_slot.path = "other.d2s".into();
        let mut other_case = selected.clone();
        other_case.row.name = "scout".into();
        for replacement in [other_edition, other_slot, other_case] {
            for difficulty in [None, Some(0)] {
                let err = choose(std::slice::from_ref(&selected), std::slice::from_ref(&replacement), "Scout", difficulty).unwrap_err();
                assert!(err.contains("edition changed"), "{err}");
            }
        }
    }

    #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos"))]
    #[test]
    fn native_upload_binds_birth_and_mode_but_uses_current_progress() {
        offline_roster::create_scan::Roots::with_test_snapshot(true, |root, _, _| {
            let listed = root.read().unwrap();
            let c = &listed[0];
            let bytes = std::fs::read(&c.path).unwrap();
            assert_eq!(c.native_birth, Some(0));
            let changed = |offset: usize, value: u8| {
                let mut image = bytes.clone();
                image[offset] = value;
                let checksum = d2_save::save_header::checksum(&image);
                image[12..16].copy_from_slice(&checksum.to_le_bytes());
                image
            };
            let mut peer = c.clone();
            peer.row.name = c.row.name.to_uppercase();
            peer.path.set_file_name("other.d2s");
            let duplicates = [c.clone(), peer];
            let mut hardcore = c.clone();
            hardcore.row.hardcore = true;
            for route in [None, Some(0)] {
                assert_eq!(&recheck_native(&listed, c, &bytes, route).unwrap(), c);
                for image in [changed(0x1c, 1), changed(0x14, 4), changed(0x14, 0x40)] {
                    assert!(recheck_native(&listed, c, &image, route).is_err());
                }
                assert!(recheck_native(&duplicates, c, &bytes, route).is_err());
                assert!(recheck_native(std::slice::from_ref(&hardcore), &hardcore, &changed(0x14, 0x0c), route).is_err());
            }
            assert!(recheck_native(&listed, c, &bytes, Some(1)).is_err());
            let progressed = recheck_native(&listed, c, &changed(0x15, 5), Some(1)).unwrap();
            assert_eq!(progressed.max_difficulty(), 1);
            assert_eq!(recheck_native(&listed, c, &changed(0x1b, 2), None).unwrap().row.level, 2);
            assert_eq!(std::fs::read(&c.path).unwrap(), bytes);
        });
    }

    #[test]
    fn native_edition_admit_supports_all_three_editions_and_validates_class_and_rescan() {
        use d2_save::d2r::game_version::{CLASSIC, EXPANSION, WARLOCK};

        let mut selected = character("Scout", PathBuf::new(), 0);
        selected.native_edition = Some(WARLOCK);
        selected.native_birth = Some(123);
        // All three editions are directly admitted with valid classes and expansion flags.
        for (edition, class, expansion) in [
            (CLASSIC, 0, false),
            (CLASSIC, 4, false),
            (EXPANSION, 0, true),
            (EXPANSION, 6, true),
            (WARLOCK, 0, true),
            (WARLOCK, 7, true),
        ] {
            let mut candidate = selected.clone();
            candidate.native_edition = Some(edition);
            candidate.row.class = class;
            candidate.row.expansion = expansion;
            check_roster_admission(std::slice::from_ref(&candidate), &candidate).unwrap();
        }
        // Invalid class/expansion pairings or unknown editions are rejected.
        for (edition, class, expansion) in [
            (CLASSIC, 5, false),
            (CLASSIC, 7, false),
            (CLASSIC, 0, true),
            (EXPANSION, 7, true),
            (EXPANSION, 0, false),
            (WARLOCK, 8, true),
            (0, 0, false),
            (4, 0, true),
        ] {
            let mut bad = selected.clone();
            bad.native_edition = Some(edition);
            bad.row.class = class;
            bad.row.expansion = expansion;
            assert!(check_roster_admission(std::slice::from_ref(&bad), &bad).is_err(), "edition={edition} class={class} exp={expansion}");
        }
        // Changing edition between list and rescan still requires refreshing the roster.
        for edition in [CLASSIC, EXPANSION] {
            let mut other = selected.clone();
            other.native_edition = Some(edition);
            other.row.expansion = edition != CLASSIC;
            let current = std::slice::from_ref(&other);
            for difficulty in [None, Some(0)] {
                let changed = choose(std::slice::from_ref(&selected), current, "Scout", difficulty).unwrap_err();
                assert!(changed.contains("edition changed"), "{changed}");
            }
        }
        let classic = character("Scout", PathBuf::new(), 0);
        check_roster_admission(&[], &classic).unwrap();
    }

    #[test]
    fn native_edition_admit_rescan_preserves_mode_but_allows_progress() {
        let mut selected = character("Scout", PathBuf::new(), 0);
        selected.native_edition = Some(d2_save::d2r::game_version::WARLOCK);
        selected.native_birth = Some(123);
        let listed = std::slice::from_ref(&selected);
        let mut current = selected.clone();
        current.progression = 5;
        current.row.level += 1;
        check_roster_admission(listed, &current).unwrap();
        current.row.hardcore = true;
        assert!(check_roster_admission(listed, &current).is_err());
        current.row.hardcore = false;
        current.row.ladder = true;
        assert!(check_roster_admission(listed, &current).is_err());
    }

    #[test]
    fn open_game_upload_limits_are_exclusive_and_mode_specific() {
        for (d2r, limit) in [(false, 8192), (true, 1_048_576)] {
            assert!(check_upload_size(d2r, "Scout", limit - 1).is_ok());
            let refusal = check_upload_size(d2r, "Scout", limit).unwrap_err();
            assert!(refusal.contains(&format!("below {limit}")), "{refusal}");
            assert!(check_upload_size(d2r, "Scout", usize::MAX).is_err());
        }
        assert!(check_upload_size(true, "Scout", 8192).is_ok());
    }

    #[test]
    fn split_saves_classic_host_and_join_require_refresh_after_a_slot_change() {
        let dir = std::env::temp_dir().join(format!("tcpip-classic-split-{}", std::process::id()));
        let dirs = ["bin", "work"].map(|part| dir.join(part).join("1.14d-saves"));
        let image = live::v96_save("Scout", 0);
        for folder in &dirs {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join("Scout.d2s"), &image).unwrap();
        }
        let saves = Saves::In(dirs.to_vec());
        let listed = saves.read();
        assert_eq!(listed[0].path, dirs[0].join("Scout.d2s"));
        std::fs::remove_file(&listed[0].path).unwrap();
        let fresh = saves.read();
        assert_eq!(fresh[0].path, dirs[1].join("Scout.d2s"));
        for route in [None, Some(0)] {
            assert!(choose(&listed, &fresh, "Scout", route).unwrap_err().contains("Refresh"));
            assert_eq!(choose(&fresh, &fresh, "Scout", route).unwrap().1, image);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn classic_selection_rechecks_the_file_before_host_or_join() {
        let dir = std::env::temp_dir().join(format!("tcpip-upload-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Scout.d2s");
        let roster = [character("Scout", path.clone(), 0)];
        let original = live::v96_save("Scout", 0);
        std::fs::write(&path, &original).unwrap();
        assert_eq!(choose(&roster, &roster, "Scout", None).unwrap().1, original);

        // A replacement's magic and native version already rule out a classic upload.
        let mut header = original[..8].to_vec();
        header[4..8].copy_from_slice(&crate::ruleset::D2R_SAVE_VERSION.to_le_bytes());
        std::fs::write(&path, header).unwrap();
        for difficulty in [None, Some(0)] {
            let error = choose(&roster, &roster, "Scout", difficulty).unwrap_err();
            assert!(error.contains("3.4") && error.contains("1.14d"), "{error}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn native_handshake_errors_keep_the_mismatch_visible() {
        let detail = "D2RX build mismatch";
        let notice = connection_notice(true, detail);
        assert!(notice.contains(detail) && notice.contains("3.4 TCP/IP"));
        assert_eq!(connection_notice(false, detail), refusals::encode("strcantconnectserver", &[], detail));
    }

    #[test]
    fn a_refused_join_shows_the_classic_text_of_its_code() {
        let refused = SinkReport { join_failed: Some((Some(4), "D2GS refused the join with code 4".into())), ..Default::default() };
        let n = notices(&refused, false);
        assert_eq!(n.len(), 1);
        assert!(n[0].contains("strgamefailbadcharstats") && n[0].contains("code 4"), "{n:?}");
        let lost = SinkReport { join_failed: Some((None, "timed out".into())), errors: vec!["disk full".into()], ..Default::default() };
        let n = notices(&lost, true);
        assert!(n[0].contains("strcantconnectserver") && n[1].contains("disk full"), "{n:?}");
        assert!(notices(&SinkReport::default(), true).is_empty());
        // The server refuses a dead hardcore character’s rejoin with 0x15.
        let dead = SinkReport { join_failed: Some((Some(0x15), "D2GS refused the join with code 21".into())), ..Default::default() };
        let key = d2_gs::system_error::system_error_key(0x15, true);
        assert!(notices(&dead, true)[0].contains(key), "{key}");
    }

    #[test]
    fn the_worker_sends_the_local_roster_and_refuses_a_join_nobody_answers() {
        let dir = std::env::temp_dir().join(format!("tcpip-ui-worker-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = ServerConfig { exe: "./no-such-d2-server.exe".into(), data: "d2r".into(), data_dir: ".".into(), ready_timeout: Duration::from_secs(1), realm_proof_tls: server::HostProofTls::Disabled };
        let w = Worker::tcpip(config, Saves::In(vec![dir.clone()]));
        assert!(matches!(w.replies.recv_timeout(Duration::from_secs(5)), Ok(Reply::Looks(l)) if l.is_empty()));
        assert!(matches!(w.replies.recv_timeout(Duration::from_secs(5)), Ok(Reply::Characters(r)) if r.is_empty()));
        let expect = |embedded: &str| if EMBEDDED { embedded.to_string() } else { "no embedded game".into() };
        w.send(Cmd::JoinTcpip { character: "Nobody".into(), address: "not an address".into() });
        assert!(matches!(w.replies.recv_timeout(Duration::from_secs(5)), Ok(Reply::Error(e)) if e.contains(&expect("not an address"))));
        w.send(Cmd::HostTcpip { character: "Nobody".into(), difficulty: 0, public: false, port: 4000, terror_zones: false });
        assert!(matches!(w.replies.recv_timeout(Duration::from_secs(5)), Ok(Reply::Error(e)) if e.contains(&expect("no save file"))));
        drop(w);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn duplicate_name_error_lists_character_and_colliding_paths() {
        let p1 = PathBuf::from("C:/saves/WarlockTest.d2s");
        let p2 = PathBuf::from("C:/other/warlock-1234-5678.d2s");
        let msg = duplicate_name_error("WarlockTest", &[p1.clone(), p2.clone()]);
        assert!(msg.contains("WarlockTest"), "{msg}");
        assert!(msg.contains("WarlockTest.d2s"), "{msg}");
        assert!(msg.contains("warlock-1234-5678.d2s"), "{msg}");
    }

    #[test]
    fn worker_delete_character_removes_file_and_refreshes_roster() {
        let dir = std::env::temp_dir().join(format!("tcpip-ui-delete-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let save = dir.join("Scout.d2s");
        std::fs::write(&save, live::v96_save("Scout", 3)).unwrap();
        let config = ServerConfig { exe: "./no-such-d2-server.exe".into(), data: "d2r".into(), data_dir: ".".into(), ready_timeout: Duration::from_secs(1), realm_proof_tls: server::HostProofTls::Disabled };
        let w = Worker::tcpip(config, Saves::In(vec![dir.clone()]));
        assert!(matches!(w.replies.recv_timeout(Duration::from_secs(5)), Ok(Reply::Looks(l)) if l.len() == 1));
        assert!(matches!(w.replies.recv_timeout(Duration::from_secs(5)), Ok(Reply::Characters(r)) if r.len() == 1 && r[0].0.name == "Scout"));
        w.send(Cmd::DeleteCharacter("Scout".into()));
        assert!(matches!(w.replies.recv_timeout(Duration::from_secs(5)), Ok(Reply::Looks(l)) if l.is_empty()));
        assert!(matches!(w.replies.recv_timeout(Duration::from_secs(5)), Ok(Reply::Characters(r)) if r.is_empty()));
        assert!(!save.exists(), "deleted .d2s must be removed from disk");
        drop(w);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(all(test, windows, feature = "world"))]
mod hosted_accounting_tests {
    use super::*;
    use crate::realm_ui::tcpip::control::{Event, PROTOCOL};
    use d2_gs::d2gs_messages::ServerMessage;
    use server::{Launch, Output, Process, ShutdownOutcome};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::{fs, io};

    // A simulated control pipe lets Warm track the real command IDs,
    // handles the stop and keeps the save events for the worker's final comparison.
    #[derive(Clone, Copy)]
    struct Script {
        player: &'static str,
        sends: usize,
        save_on_stop: bool,
        reuse: bool,
    }

    struct Pipe {
        script: Script,
        out: Sender<Output>,
        active: Option<String>,
        done: bool,
    }

    impl Launch for Script {
        type P = Pipe;

        fn launch(&mut self) -> Result<(Pipe, Receiver<Output>), String> {
            let (out, rx) = mpsc::channel();
            out.send(Output::Event(Event::Ready {
                protocol: PROTOCOL,
                server: "fixture".into(),
                data: "d2r".into(),
                data_build: None,
                load_ms: 0,
            }))
            .unwrap();
            Ok((
                Pipe {
                    script: *self,
                    out,
                    active: None,
                    done: false,
                },
                rx,
            ))
        }
    }

    impl Process for Pipe {
        fn send(&mut self, line: &str) -> io::Result<()> {
            let command: serde_json::Value = serde_json::from_str(line).unwrap();
            let id = command["id"].as_str().map(str::to_owned);
            let emit = |event| self.out.send(Output::Event(event)).unwrap();
            match command["cmd"].as_str().unwrap() {
                "host" => {
                    assert!(id.is_some() && self.active.is_none());
                    self.active = id.clone();
                    emit(Event::Listening {
                        id: id.clone(),
                        addr: "127.0.0.1:4123".into(),
                    });
                    let name = self.script.player.to_owned();
                    if self.script.reuse {
                        // This other player keeps the public game alive across both visits.
                        emit(Event::Joined {
                            id: id.clone(),
                            seat: 0,
                            name: "Keeper".into(),
                            class: "Amazon".into(),
                        });
                    }
                    for visit in 0..=usize::from(self.script.reuse) {
                        emit(Event::Joined {
                            id: id.clone(),
                            seat: 1,
                            name: name.clone(),
                            class: "Warlock".into(),
                        });
                        if self.script.save_on_stop {
                            return Ok(());
                        }
                        if self.script.reuse && visit == 1 {
                            // Late output from a different host cannot alter the new visit.
                            emit(Event::Save {
                                id: Some("old".into()),
                                name: name.clone(),
                                bytes: 1000,
                                reason: "leave".into(),
                            });
                        }
                        for part in 0..self.script.sends {
                            emit(Event::Save {
                                id: id.clone(),
                                name: name.clone(),
                                bytes: 1000,
                                reason: (if part + 1 == self.script.sends { "leave" } else { "checkpoint" }).into(),
                            });
                        }
                        emit(Event::Left {
                            id: id.clone(),
                            seat: 1,
                            name: name.clone(),
                            cause: (if self.script.reuse && visit == 0 { "dropped" } else { "left" }).into(),
                        });
                    }
                }
                "stop-host" => {
                    assert_eq!(self.active.take(), id);
                    if self.script.save_on_stop {
                        // The guest is still seated when the refused host stops the game.
                        let name = self.script.player.to_owned();
                        emit(Event::Save {
                            id: id.clone(),
                            name: name.clone(),
                            bytes: 1000,
                            reason: "end".into(),
                        });
                        emit(Event::Left {
                            id: id.clone(),
                            seat: 1,
                            name,
                            cause: "ended".into(),
                        });
                    }
                    if self.script.reuse {
                        emit(Event::Save {
                            id: id.clone(),
                            name: "Keeper".into(),
                            bytes: 900,
                            reason: "end".into(),
                        });
                        emit(Event::Left {
                            id: id.clone(),
                            seat: 0,
                            name: "Keeper".into(),
                            cause: "ended".into(),
                        });
                    }
                    emit(Event::HostEnded {
                        id,
                        reason: "stopped".into(),
                    });
                }
                "shutdown" => {
                    self.done = true;
                    emit(Event::Bye);
                }
                _ => panic!("unexpected host command"),
            }
            Ok(())
        }

        fn close_stdin(&mut self) {}
        fn try_wait(&mut self) -> io::Result<Option<i32>> {
            Ok(self.done.then_some(0))
        }
        fn kill(&mut self) -> io::Result<()> {
            panic!("host should have stopped cleanly")
        }
    }

    #[derive(Clone, Copy)]
    enum Local {
        Changed,
        Joined,
        Reused,
        ReusedMissing,
        IllegalJoin,
        BadFile,
    }

    fn check_return(player: &'static str, local: Local) {
        let reuse = matches!(local, Local::Reused | Local::ReusedMissing);
        let joined = reuse || matches!(local, Local::Joined);
        let save_on_stop = matches!(local, Local::IllegalJoin | Local::BadFile);
        offline_roster::create_scan::Roots::with_test_snapshot(false, |root, _, _| {
            let slot = root.directory().join("slot.d2s");
            drop(root);
            let game = OpenGame::synthetic_ticket(slot.clone());
            let selected = LocalCharacter::native(slot.clone(), game.save.as_slice()).unwrap();
            fs::write(&slot, game.save.as_slice()).unwrap();
            let sends = if matches!(local, Local::Joined | Local::ReusedMissing) { 2 } else { 1 };
            let mut worker = Tcpip {
                warm: Warm::new(
                    Script {
                        player,
                        sends,
                        save_on_stop,
                        reuse,
                    },
                    Duration::from_secs(2),
                ),
                saves: Saves::In(vec![]),
                listed: vec![],
                returns: GameReturns::default(),
                game: None,
            };
            let spec = HostSpec {
                bind: "127.0.0.1:0".parse().unwrap(),
                seats: 8,
                game: GameSpec {
                    name: "Test".into(),
                    difficulty: 0,
                    hardcore: true,
                    classic: false,
                    edition: None,
                    native_creator: None,
                },
            };
            let hosted = worker.warm.host(&spec, &mut |_| {}).unwrap();
            if reuse {
                // Both visits are queued. A stale departure would report "dropped".
                assert_eq!(
                    worker.warm.wait_departed(&hosted.id, player, Duration::ZERO),
                    server::Departure::Left("left".into())
                );
            }
            let reservation = worker.returns.reserve(ReturnTo::CharacterSelect).unwrap();
            let generation = worker.returns.handoff(reservation);
            worker.game = Some(OpenRun {
                sink: game.sink.clone(),
                selected,
                hosted: Some(HostedRun {
                    id: hosted.id.clone(),
                    plan: StopPlan::PUBLIC,
                    character: game.character.clone(),
                }),
                edited: None,
            });

            let mut updated = game.save.as_ref().clone();
            updated[0x15] = 5;
            let checksum = d2_save::save_header::checksum(&updated);
            updated[12..16].copy_from_slice(&checksum.to_le_bytes());
            let expected = if joined {
                game.sink.left();
                for part in d2_gs::open_game::return_parts(&updated) {
                    game.sink.frame(&ServerMessage::SavePart(part).encode());
                }
                game.sink.frame(&[open::GAME_EXIT]);
                assert!(final_save(true, &game.sink.report()));
                (!matches!(local, Local::Reused)).then(|| {
                    "The character's save was not fully written back: The server sent 2 saves for Hero and the client wrote 1.".to_owned()
                })
            } else if save_on_stop {
                use d2_gs::d2gs_messages::s2c;
                use d2_gs::system_error::code;

                let (expected_code, key) = if matches!(local, Local::IllegalJoin) {
                    game.assert_bootstrap_refusal();
                    (code::ILLEGAL_JOIN, "strgamefailillegaljoin")
                } else {
                    let error = s2c::SystemError { error_code: code::BAD_FILE };
                    game.sink.frame(&ServerMessage::SystemError(error).encode());
                    (code::BAD_FILE, "strgamefailbadfile")
                };
                let end = game.sink.wait_ended(Duration::ZERO);
                assert!(end.ended && end.errors.is_empty());
                assert_eq!((end.written, end.after_leave), (0, 0));
                let (code, detail) = end.join_failed.unwrap();
                assert_eq!(code, Some(expected_code));
                Some(refusals::encode(key, &[], &detail))
            } else {
                // A different current primary rejects the host's own ticket before its socket opens.
                fs::write(&slot, &updated).unwrap();
                game.assert_local_refusal();
                let (code, detail) = game.sink.report().join_failed.unwrap();
                assert_eq!(code, None);
                assert!(detail.contains("selected 3.4 save changed"));
                assert!(connection_notice(true, &detail).ends_with(&detail));
                Some(connection_notice(crate::ruleset::d2r(), &detail))
            };

            let (tx, rx) = mpsc::channel();
            worker.game_ended(generation, &tx);
            worker.game_ended(generation, &tx);
            assert!(
                matches!(rx.try_recv(), Ok(Reply::GameReturned(r)) if r.key() == (generation, ReturnTo::CharacterSelect))
            );
            if let Some(expected) = expected {
                assert!(matches!(rx.try_recv(), Ok(Reply::Error(e)) if e == expected));
            }
            assert!(rx.try_recv().is_err(), "another notice would replace the first");
            let log = worker.warm.game().unwrap();
            assert_eq!(log.id, hosted.id);
            if reuse {
                assert_eq!(log.local_sends(player, 1), sends);
                assert_eq!(log.saves_of("Keeper"), 1);
            }
            let sends = if reuse { sends * 2 } else { sends };
            assert_eq!(log.saves_of(player), sends);
            assert_eq!(log.saves_of("Hero"), if player == "Other" { 0 } else { sends });
            assert_eq!(log.ended.as_deref(), Some("stopped"));
            assert!(worker.game.is_none() && worker.returns.reserve(ReturnTo::CharacterSelect).is_some());
            let primary = if save_on_stop { game.save.as_slice() } else { updated.as_slice() };
            assert_eq!(fs::read(&slot).unwrap(), primary);
            let backup = open::sibling(&slot, "bak");
            if joined {
                assert_eq!(fs::read(backup).unwrap(), *game.save);
            } else {
                assert!(!backup.exists());
            }
            assert_eq!(
                worker.warm.shutdown(Duration::from_secs(2)),
                ShutdownOutcome::Bye(Some(0))
            );
        });
    }

    /// The tests that use the one hub or the one open ticket of the process.
    static HUB: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum LastSave {
        None,
        /// The one of a checkpoint was written, and the game ended without another one.
        Checkpoint,
        /// The one of a checkpoint was written, the one after it was not.
        Failed,
        /// It was written, but the server sent one more.
        Short,
        /// A checkpoint started before the leave and was written after it. Then the server confirmed the exit, or not.
        Crossing { exit: bool },
        /// It was written, but the server did not confirm the exit.
        NoExit,
        /// A checkpoint was on its way, and the final one replaced it.
        Replaced,
        /// The window never took the game.
        Untaken,
        Written,
    }

    /// An edit of an item waits for a game with this end, as does one from the game before. Both go on only with the
    /// final save.
    fn check_waiting_edits(classic: bool, last: LastSave) {
        use theorycrafter::edits::{Edit, Place, Seen, Target};
        let _one = HUB.lock().unwrap_or_else(|e| e.into_inner());
        let hub = theorycrafter::hub::hub();
        offline_roster::create_scan::Roots::with_test_snapshot(false, |root, _, _| {
            let slot = root.directory().join("Hero.d2s");
            drop(root);
            let game = if classic {
                let save = live::v96_save("Hero", 1);
                let sink = SaveSink::for_upload(slot.clone(), &save);
                OpenGame { save: Arc::new(save), sink, ..OpenGame::synthetic_ticket(slot.clone()) }
            } else {
                OpenGame::synthetic_ticket(slot.clone())
            };
            let start = game.save.as_ref().clone();
            fs::write(&slot, &start).unwrap();
            let mut played = start.clone();
            played[if classic { 0x10 } else { 0x15 }] = 5;
            let checksum = d2_save::save_header::checksum(&played);
            played[12..16].copy_from_slice(&checksum.to_le_bytes());
            let listed = |save: &[u8]| {
                if !classic {
                    return LocalCharacter::native(slot.clone(), save).unwrap();
                }
                let mut all = Saves::In(vec![slot.parent().unwrap().to_path_buf()]).read();
                assert!(all.len() == 1 && all[0].native_edition.is_none());
                all.remove(0)
            };
            let selected = listed(&start);
            let hero = |save: &[u8], number| hosted_hero(&listed(save), save, number);
            let waits = |save: &[u8]| {
                let (own, held) = hub.edits_for(&hero(save, 0));
                (own.len(), held)
            };
            let delete = || {
                let target = Target { place: Place::Worn(1), code: "cap".into(), id: Some(7), seen: Seen::default(), lost: false };
                hub.game().queue(Edit::Delete { target }).unwrap();
            };
            // Numbers that no other game has.
            static GAMES: AtomicU64 = AtomicU64::new(u64::MAX / 2);
            let [before, number] = [(); 2].map(|()| GAMES.fetch_add(1, Ordering::Relaxed));
            hub.set_hosted(Some(hero(&start, before)));
            delete();
            hub.set_hosted(None);
            hub.saved(before, &theorycrafter::digest(&start));
            assert_eq!(waits(&start), (1, 0));
            hub.set_hosted(Some(hero(&start, number)));
            delete();

            let sends = match last {
                LastSave::None | LastSave::Untaken => 0,
                LastSave::Checkpoint | LastSave::Crossing { .. } | LastSave::NoExit | LastSave::Replaced => 1,
                LastSave::Failed | LastSave::Short | LastSave::Written => 2,
            };
            let script = Script { player: "Hero", sends, save_on_stop: false, reuse: false };
            let mut worker = Tcpip {
                warm: Warm::new(script, Duration::from_secs(2)), saves: Saves::In(vec![]), listed: vec![], returns: GameReturns::default(), game: None,
            };
            let hosted = worker.warm.host(&host_spec(&selected, 0, HostChoice { public: false, port: 4000 }, false), &mut |_| {}).unwrap();
            worker.game = Some(OpenRun {
                sink: game.sink.clone(),
                selected,
                hosted: Some(HostedRun { id: hosted.id, plan: StopPlan::PUBLIC, character: "Hero".into() }),
                edited: Some(EditedRun { number, start: theorycrafter::digest(&start) }),
            });
            let send = |save: &[u8]| {
                for part in d2_gs::open_game::return_parts(save) {
                    game.sink.frame(&ServerMessage::SavePart(part).encode());
                }
            };
            let part = |save: &[u8], which: std::ops::Range<usize>| {
                for part in d2_gs::open_game::return_parts(save).into_iter().take(which.end).skip(which.start) {
                    game.sink.frame(&ServerMessage::SavePart(part).encode());
                }
            };
            match last {
                LastSave::Checkpoint | LastSave::Failed | LastSave::Written => {
                    send(&start);
                    assert_eq!(game.sink.report().written, 1);
                }
                LastSave::Crossing { .. } => part(&played, 0..1),
                LastSave::Replaced => part(&start, 0..1),
                LastSave::Untaken => open::offer(game.clone()),
                _ => {}
            }
            if last != LastSave::Untaken {
                game.sink.left();
            }
            match last {
                LastSave::None | LastSave::Checkpoint | LastSave::Untaken => {}
                LastSave::Crossing { .. } => part(&played, 1..usize::MAX),
                LastSave::Failed => {
                    // Another program is at the file while the final save arrives, and then the checkpoint is back. A
                    // classic save would overwrite the other contents, but not a file that is in the way of its own.
                    let taken = if classic { open::sibling(&slot, "tmp") } else { slot.clone() };
                    fs::write(&taken, b"another program").unwrap();
                    send(&played);
                    if classic { fs::remove_file(&taken).unwrap() } else { fs::write(&slot, &start).unwrap() }
                    let report = game.sink.report();
                    assert!(report.written == 1 && !report.errors.is_empty(), "{report:?}");
                }
                LastSave::Short | LastSave::NoExit | LastSave::Replaced | LastSave::Written => send(&played),
            }
            match last {
                LastSave::Untaken => {}
                LastSave::Crossing { exit: false } | LastSave::NoExit => game.sink.end(),
                _ => game.sink.frame(&[open::GAME_EXIT]),
            }
            let (_, finished) = worker.finish();

            let final_one = matches!(last, LastSave::Replaced | LastSave::Written);
            // A classic roster also takes what was written without this certainty. Waiting changes do not.
            let roster = final_one || classic && matches!(last, LastSave::Crossing { .. } | LastSave::NoExit);
            assert_eq!(finished.is_some(), roster, "{last:?}");
            let file = fs::read(&slot).unwrap();
            let old = matches!(last, LastSave::None | LastSave::Checkpoint | LastSave::Failed | LastSave::Untaken);
            assert!(file == if old { start.clone() } else { played }, "{last:?}");
            let went_on = final_one || last == LastSave::Untaken;
            assert_eq!(waits(&file), if went_on { (2, 0) } else { (0, 2) }, "{last:?}");
            if final_one {
                assert_eq!(waits(&start), (0, 2), "an older save comes back");
            }
            assert!(!open::is_pending(&game.sink));
            hub.game().cancel_all().unwrap();
            assert_eq!(worker.warm.shutdown(Duration::from_secs(2)), ShutdownOutcome::Bye(Some(0)));
        });
    }

    #[test]
    fn waiting_edits_go_on_with_the_final_save() {
        for classic in [false, true] {
            check_waiting_edits(classic, LastSave::Written);
            check_waiting_edits(classic, LastSave::Replaced);
        }
    }

    #[test]
    fn waiting_edits_go_on_after_a_game_that_nobody_entered() {
        for classic in [false, true] {
            check_waiting_edits(classic, LastSave::Untaken);
        }
    }

    #[test]
    fn waiting_edits_are_held_without_a_final_save() {
        for classic in [false, true] {
            for last in [
                LastSave::None, LastSave::Checkpoint, LastSave::Failed, LastSave::Short, LastSave::Crossing { exit: false },
                LastSave::Crossing { exit: true }, LastSave::NoExit,
            ] {
                check_waiting_edits(classic, last);
            }
        }
    }

    /// Another program saves the hero between its choice and the edit. Nothing starts, and the next try works.
    #[test]
    fn a_save_conflict_stops_the_launch_and_a_retry_succeeds() {
        let _one = HUB.lock().unwrap_or_else(|e| e.into_inner());
        offline_roster::create_scan::Roots::with_test_snapshot(false, |root, _, _| {
            let dir = root.directory().to_path_buf();
            drop(root);
            let file = dir.join("Mira.d2s");
            // The same hero with another difference each.
            let save = |mark: u8| {
                let mut bytes = live::v96_save("Mira", 1);
                bytes[0x10] = mark;
                let checksum = d2_save::save_header::checksum(&bytes);
                bytes[12..16].copy_from_slice(&checksum.to_le_bytes());
                bytes
            };
            let [old, newer, edited, older_backup] = [0, 1, 2, 3].map(save);
            fs::write(&file, &old).unwrap();
            let kept = open::sibling(&file, "bak");
            fs::write(&kept, &older_backup).unwrap();
            let saves = Saves::In(vec![dir.clone()]);
            let script = Script { player: "Mira", sends: 1, save_on_stop: false, reuse: false };
            let mut worker = Tcpip {
                warm: Warm::new(script, Duration::from_secs(2)), listed: saves.read(), saves, returns: GameReturns::default(), game: None,
            };
            assert_eq!(worker.listed.len(), 1);
            let (tx, _rx) = mpsc::channel();
            let private = HostChoice { public: false, port: 4000 };
            let backups = || fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains(".edited.")).map(|e| e.path()).collect::<Vec<_>>();
            let done = std::cell::Cell::new(false);

            let refused = worker.host_edited("Mira", 0, private, false, &tx, Some(|c, chosen| {
                assert_eq!(chosen, old);
                fs::write(&file, &newer).unwrap();
                with_edit(c, chosen, Ok(&edited), || done.set(true))
            }));
            assert!(matches!(&refused, Reply::Error(e) if e.contains("save file changed")), "{refused:?}");
            assert!(!done.get() && worker.game.is_none() && worker.warm.game().is_none(), "no game and no offer");
            assert!(worker.returns.reserve(ReturnTo::CharacterSelect).is_some(), "the reservation is free again");
            assert_eq!((fs::read(&file).unwrap(), fs::read(&kept).unwrap()), (newer.clone(), older_backup.clone()));
            assert!(backups().is_empty());

            worker.listed = worker.saves.read();
            let joined = worker.host_edited("Mira", 0, private, false, &tx, Some(|c, chosen| with_edit(c, chosen, Ok(&edited), || done.set(true))));
            assert!(matches!(joined, Reply::Joined(_)), "{joined:?}");
            assert!(done.get() && worker.game.is_some());
            assert_eq!(fs::read(&file).unwrap(), edited);
            assert_eq!(backups().iter().map(|b| fs::read(b).unwrap()).collect::<Vec<_>>(), [newer]);
            assert_eq!(fs::read(&kept).unwrap(), older_backup);
            worker.finish();
            assert_eq!(worker.warm.shutdown(Duration::from_secs(2)), ShutdownOutcome::Bye(Some(0)));
        });
    }

    #[test]
    fn guest_saves_cannot_replace_the_local_refusal() {
        check_return("hERO", Local::Changed);
        check_return("Other", Local::Changed);
    }

    #[test]
    fn guest_save_during_stop_preserves_both_server_refusal_paths() {
        check_return("Hero", Local::IllegalJoin);
        check_return("hERO", Local::BadFile);
    }

    #[test]
    fn joined_local_undercount_still_reports_the_missing_write() {
        check_return("Hero", Local::Joined);
    }

    #[test]
    fn sequential_occupants_do_not_add_a_guest_save_to_the_local_return() {
        check_return("Hero", Local::Reused);
    }

    #[test]
    fn every_possible_occupant_sent_more_than_the_local_sink_wrote() {
        check_return("Hero", Local::ReusedMissing);
    }
}
