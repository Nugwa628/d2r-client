//! Client-side zero-overhead 256-bit decoded packet hooks, native difficulty scaling routing,
//! `0xEC` corpse transport (`ragdoll-physics`) codec & state bridge, and [`ModWorldBridge`]
//! snapshot provider.
//!
//! Unsubscribed opcodes short-circuit via a single relaxed atomic bit test (`~1 ns`, zero locks,
//! zero allocations, zero serialization). Subscribed opcodes convert through the canonical
//! little-endian binary ABI (`d2_gs::mod_packets::binary`, `MOD_BIN_ABI_VERSION = 1`) and dispatch
//! `Allow` / `Block` / `Modify` verdicts across active mods with zero JSON overhead.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use d2_gs::d2gs::{Position, Session, WorldEvent};
use d2_gs::d2gs_messages::ClientMessage;
use d2_gs::d2r::{CAP_DIFFICULTY_SCALING, Profile};
use d2_gs::mod_packets::{self, ModPacketTables};
use d2_gs::monsters::{
    AssignTables, MonsterClassId, MonsterPacket, ServerUnitId, UNIT_MONSTER, mode,
};
use d2_gs::movement::MoveCommand;
use d2_gs::skill_casts::CastCommand;
use d2_gs::unit_states::SendWidth;
use d2_items::item_stats::StatDefs;
use d2_mod::{
    AtomicOpcodeMask, ModManager, ModNetSender, ModNetTarget, ModWorldBridge, OpcodeMask,
    PacketDirection, PacketVerdict, SessionPolicy, WorldUnitSnapshot,
};
use d2_tables::table::Table;
use d2_tables::{BaseColumns, SaveTables, StatColumns, TxtSaveTables};
use d2r_assets::item_catalog::{ARMOR, CatalogFiles, ITEMSTATCOST, ITEMTYPES, MISC, WEAPONS};
use d2r_assets::monster_catalog::MonsterCatalog;

use crate::classic_tables::{ClassicFiles, TableView};
use crate::monsters::{CatalogAssignTables, CorpsePresentation, MonsterRank, MonsterRegistry};
use crate::server_stats::ServerColumns;
use crate::world::ClientWorld;

// ---------------------------------------------------------------------------
// 1. Zero-overhead 256-bit lock-free opcode masks & decoded packet interception
// ---------------------------------------------------------------------------

/// Result of running on-demand decoded S2C packet hooks on a received server frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InterceptedPacket {
    /// Process the original S2C bytes unchanged.
    Allow,
    /// Suppress/drop the S2C frame completely.
    Block,
    /// Replace the S2C frame with newly encoded bytes from the mutated structured packet.
    Modify(Vec<u8>),
}

/// Result of running on-demand decoded C2S packet hooks on an outbound typed [`ClientMessage`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InterceptedClientMessage {
    /// Send the original C2S message unchanged.
    Allow,
    /// Suppress/drop the C2S message without writing to the socket.
    Block,
    /// Send the validated canonical binary C2S packet buffer (`[abi_ver=1][dir=0][opcode][payload...]`)
    /// returned by active mod packet hooks via [`Session::send_c2s_bin`].
    Modify(Vec<u8>),
}

/// Process-wide lock-free 256-bit masks for ~1 ns on-demand client packet hook checks.
static C2S_PACKET_MASK: AtomicOpcodeMask = AtomicOpcodeMask::new();
static S2C_PACKET_MASK: AtomicOpcodeMask = AtomicOpcodeMask::new();

/// Fast-path check (~1 ns relaxed atomic bit test) whether any active client mod hooks C2S `opcode`.
#[inline]
pub fn has_c2s_packet_hook(opcode: u8) -> bool {
    C2S_PACKET_MASK.contains(opcode)
}

/// Fast-path check (~1 ns relaxed atomic bit test) whether any active client mod hooks S2C `opcode`.
#[inline]
pub fn has_s2c_packet_hook(opcode: u8) -> bool {
    S2C_PACKET_MASK.contains(opcode)
}

/// Returns `true` if any C2S opcode bit is currently subscribed.
#[inline]
pub fn has_any_c2s_packet_hooks() -> bool {
    !C2S_PACKET_MASK.is_empty()
}

/// Returns `true` if any S2C opcode bit is currently subscribed.
#[inline]
pub fn has_any_s2c_packet_hooks() -> bool {
    !S2C_PACKET_MASK.is_empty()
}

/// Publishes the combined C2S and S2C 256-bit opcode masks from the active [`ModManager`].
pub fn store_packet_masks(c2s: OpcodeMask, s2c: OpcodeMask) {
    C2S_PACKET_MASK.store(c2s);
    S2C_PACKET_MASK.store(s2c);
}

/// Clears both process-wide 256-bit packet hook masks.
pub fn clear_packet_masks() {
    C2S_PACKET_MASK.store(OpcodeMask::EMPTY);
    S2C_PACKET_MASK.store(OpcodeMask::EMPTY);
}

/// Returns `true` for S2C opcodes whose variable bitstreams expand via [`ModPacketTables`]:
/// `0x9C` (`ItemWorld`), `0x9D` (`ItemOwned`), `0xAC` (`AssignNpc`), `0xA8` (`SetState`),
/// and `0xAA` (`AddState`).
#[inline]
pub const fn needs_bitstream_tables(opcode: u8) -> bool {
    matches!(opcode, 0x9C | 0x9D | 0xAC | 0xA8 | 0xAA)
}

/// `'static` [`AssignTables`] adapter backed by a shared [`MonsterCatalog`].
pub struct SharedMonsterAssignTables(pub Arc<MonsterCatalog>);

impl AssignTables for SharedMonsterAssignTables {
    fn comp_info(&self, class: MonsterClassId, component: usize) -> Option<u32> {
        CatalogAssignTables(&self.0).comp_info(class, component)
    }

    fn stat_send_bits(&self, stat: u16) -> Option<(u8, u8)> {
        CatalogAssignTables(&self.0).stat_send_bits(stat)
    }
}

/// [`SaveTables`] adapter combining parsed base item tables with optional server-specific
/// [`StatDefs`] (used for Classic 1.14d sessions whose `ItemStatCost.txt` widths differ from
/// installed D2R tables).
pub struct ClientSaveTables {
    bases: TxtSaveTables,
    classic_stats: Option<StatDefs>,
}

impl ClientSaveTables {
    pub fn from_d2r_save_tables(bases: TxtSaveTables) -> Self {
        Self {
            bases,
            classic_stats: None,
        }
    }

    pub fn with_classic_stats(bases: TxtSaveTables, stats: StatDefs) -> Self {
        Self {
            bases,
            classic_stats: Some(stats),
        }
    }
}

impl SaveTables for ClientSaveTables {
    fn base(&self, code: [u8; 4]) -> Option<BaseColumns> {
        self.bases.base(code)
    }

    fn stat(&self, id: u16) -> Option<StatColumns> {
        if let Some(classic) = &self.classic_stats {
            let def = classic.get(id)?;
            Some(StatColumns {
                save_bits: u32::from(def.save_bits),
                save_add: def.save_add,
                save_param_bits: u32::from(def.param_bits),
                csv_bits: 0,
                csv_param: 0,
                val_shift: u32::from(def.val_shift),
            })
        } else {
            self.bases.stat(id)
        }
    }
}

/// Client-side [`ModPacketTables`] implementation backed by loaded `.txt` tables:
/// - `item_tables`: [`SaveTables`] (`itemstatcost.txt`, `itemtypes.txt`, `weapons.txt`,
///   `armor.txt`, `misc.txt`) for `0x9C` / `0x9D` item bitstreams;
/// - `assign_tables`: [`AssignTables`] (`MonsterCatalog` / `monstats2.txt` + `itemstatcost.txt`)
///   for `0xAC` monster assignment bitstreams;
/// - `state_widths`: `itemstatcost.txt` `(Send Bits, Send Param Bits, Signed)` for `0xA8` / `0xAA`.
pub struct ClientModPacketTables {
    item_tables: Option<Box<dyn SaveTables + Send + Sync>>,
    assign_tables: Option<Box<dyn AssignTables + Send + Sync>>,
    state_widths: BTreeMap<u16, SendWidth>,
}

impl ClientModPacketTables {
    /// Builds a table bundle from explicit trait objects and state stat widths.
    pub fn new(
        item_tables: Option<Box<dyn SaveTables + Send + Sync>>,
        assign_tables: Option<Box<dyn AssignTables + Send + Sync>>,
        state_widths: BTreeMap<u16, SendWidth>,
    ) -> Self {
        Self {
            item_tables,
            assign_tables,
            state_widths,
        }
    }

    /// Builds a table bundle from concrete client table structures.
    pub fn from_txt(
        save_tables: Option<TxtSaveTables>,
        monster_catalog: Option<Arc<MonsterCatalog>>,
        state_widths: BTreeMap<u16, SendWidth>,
    ) -> Self {
        Self {
            item_tables: save_tables
                .map(|t| Box::new(t) as Box<dyn SaveTables + Send + Sync>),
            assign_tables: monster_catalog
                .map(|c| Box::new(SharedMonsterAssignTables(c)) as Box<dyn AssignTables + Send + Sync>),
            state_widths,
        }
    }

    /// Loads D2R `.txt` bitstream tables directly from `files` (and optional `monster_catalog`).
    pub fn from_d2r_files(
        files: &impl CatalogFiles,
        monster_catalog: Option<Arc<MonsterCatalog>>,
    ) -> Result<Self, String> {
        let save_tables = parse_d2r_save_tables(files)?;
        let state_widths = match ServerColumns::read_d2r(files)? {
            ServerColumns::D2r { state_widths, .. } => state_widths,
            _ => BTreeMap::new(),
        };
        Ok(Self::from_txt(Some(save_tables), monster_catalog, state_widths))
    }

    /// Builds the active session's [`ClientModPacketTables`] from `world` and `ServerColumns`.
    ///
    /// Returns `None` when no table source is available (e.g. headless unit tests without game
    /// files or server stat tables), allowing S2C hooks to fall back cleanly to raw/header decode.
    pub fn from_world(world: &ClientWorld) -> Option<Self> {
        Self::load_for_session(
            world.monsters.catalog_arc(),
            world.resistance.send_widths().clone(),
        )
    }

    /// Builds the session's [`ClientModPacketTables`] from `ServerColumns::from_env()`, active
    /// game files, a monster catalog, and state stat widths.
    pub fn load_for_session(
        monster_catalog: Option<Arc<MonsterCatalog>>,
        mut state_widths: BTreeMap<u16, SendWidth>,
    ) -> Option<Self> {
        let columns = ServerColumns::from_env();
        if state_widths.is_empty()
            && let Ok(widths) = columns.state_widths()
        {
            state_widths.clone_from(widths);
        }
        let item_tables: Option<Box<dyn SaveTables + Send + Sync>> =
            load_session_save_tables(columns);
        let assign_tables: Option<Box<dyn AssignTables + Send + Sync>> = monster_catalog
            .map(|c| Box::new(SharedMonsterAssignTables(c)) as Box<dyn AssignTables + Send + Sync>);
        if item_tables.is_none() && assign_tables.is_none() && state_widths.is_empty() {
            return None;
        }
        Some(Self {
            item_tables,
            assign_tables,
            state_widths,
        })
    }

    /// Returns `true` if at least one table category is populated.
    pub fn has_any_tables(&self) -> bool {
        self.item_tables.is_some()
            || self.assign_tables.is_some()
            || !self.state_widths.is_empty()
    }
}

impl ModPacketTables for ClientModPacketTables {
    fn item_tables(&self) -> Option<&dyn SaveTables> {
        self.item_tables.as_deref().map(|t| t as &dyn SaveTables)
    }

    fn assign_tables(&self) -> Option<&dyn AssignTables> {
        self.assign_tables
            .as_deref()
            .map(|t| t as &dyn AssignTables)
    }

    fn state_stat_width(&self, stat: u16) -> Option<SendWidth> {
        self.state_widths.get(&stat).copied()
    }
}

fn read_catalog_table(files: &impl CatalogFiles, path: &str) -> Result<Table, String> {
    let bytes = files.read(path).map_err(|why| format!("{path}: {why}"))?;
    Ok(Table::parse(
        path,
        bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes),
    ))
}

fn parse_d2r_save_tables(files: &impl CatalogFiles) -> Result<TxtSaveTables, String> {
    let isc = read_catalog_table(files, ITEMSTATCOST)?;
    let types = read_catalog_table(files, ITEMTYPES)?;
    let bases = [
        read_catalog_table(files, WEAPONS)?,
        read_catalog_table(files, ARMOR)?,
        read_catalog_table(files, MISC)?,
    ];
    TxtSaveTables::from_d2r_with_profile(&isc, &types, bases.each_ref(), crate::native_profile::data_profile())
}

fn parse_classic_save_tables(
    files: &dyn CatalogFiles,
    classic_stats: &StatDefs,
) -> Result<ClientSaveTables, String> {
    let view = ClassicFiles::with_view(files, TableView::Classic);
    let isc = read_catalog_table(&view, ITEMSTATCOST)?;
    let types = read_catalog_table(&view, ITEMTYPES)?;
    let bases = [
        read_catalog_table(&view, WEAPONS)?,
        read_catalog_table(&view, ARMOR)?,
        read_catalog_table(&view, MISC)?,
    ];
    let txt = TxtSaveTables::from_tables(&isc, &types, bases.each_ref());
    Ok(ClientSaveTables::with_classic_stats(
        txt,
        classic_stats.clone(),
    ))
}

fn load_session_save_tables(columns: &ServerColumns) -> Option<Box<dyn SaveTables + Send + Sync>> {
    let files = d2r_assets::gamefiles::active()?;
    match columns {
        ServerColumns::D2r { .. } => match parse_d2r_save_tables(files) {
            Ok(tables) => Some(Box::new(ClientSaveTables::from_d2r_save_tables(tables))),
            Err(why) => {
                eprintln!("d2r-client mod-packets: D2R item tables unavailable ({why})");
                None
            }
        },
        ServerColumns::Classic { items, .. } => match parse_classic_save_tables(files, items) {
            Ok(tables) => Some(Box::new(tables)),
            Err(why) => {
                eprintln!("d2r-client mod-packets: Classic item tables unavailable ({why})");
                None
            }
        },
        ServerColumns::Installed | ServerColumns::Missing(_) => None,
    }
}

const TABLES_UNINITIALIZED: u8 = 0;
const TABLES_UNAVAILABLE: u8 = 1;
const TABLES_READY: u8 = 2;

static SESSION_TABLES_STATE: AtomicU8 = AtomicU8::new(TABLES_UNINITIALIZED);
static SESSION_PACKET_TABLES: RwLock<Option<Arc<dyn ModPacketTables>>> = RwLock::new(None);

/// Installs explicit [`ModPacketTables`] for the active client session (and tests).
pub fn install_mod_packet_tables(tables: Arc<dyn ModPacketTables>) {
    *SESSION_PACKET_TABLES
        .write()
        .unwrap_or_else(|e| e.into_inner()) = Some(tables);
    SESSION_TABLES_STATE.store(TABLES_READY, Ordering::Release);
}

/// Clears the active session's [`ModPacketTables`] (called on disconnect/teardown).
pub fn clear_mod_packet_tables() {
    *SESSION_PACKET_TABLES
        .write()
        .unwrap_or_else(|e| e.into_inner()) = None;
    SESSION_TABLES_STATE.store(TABLES_UNINITIALIZED, Ordering::Release);
}

/// Returns the currently installed session [`ModPacketTables`], if available.
#[inline]
pub fn active_mod_packet_tables() -> Option<Arc<dyn ModPacketTables>> {
    if SESSION_TABLES_STATE.load(Ordering::Acquire) != TABLES_READY {
        return None;
    }
    SESSION_PACKET_TABLES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Lazily populates the session [`ModPacketTables`] from `world` when a subscribed mod actually
/// intercepts a bit-packed S2C packet (`0x9C`, `0x9D`, `0xAC`, `0xA8`, `0xAA`).
///
/// Zero-cost no-op for all other opcodes and once initialized for the session.
#[inline]
pub fn ensure_session_packet_tables_for_opcode(opcode: u8, world: &ClientWorld) {
    if !needs_bitstream_tables(opcode) {
        return;
    }
    if SESSION_TABLES_STATE.load(Ordering::Acquire) != TABLES_UNINITIALIZED {
        return;
    }
    init_session_packet_tables_slow(world);
}

#[cold]
fn init_session_packet_tables_slow(world: &ClientWorld) {
    match ClientModPacketTables::from_world(world) {
        Some(tables) => install_mod_packet_tables(Arc::new(tables)),
        None => {
            SESSION_TABLES_STATE.store(TABLES_UNAVAILABLE, Ordering::Release);
        }
    }
}

/// On-demand S2C decoded packet hook against the process-wide client [`ModManager`].
///
/// Short-circuits in ~1 ns with zero allocations when `frame[0]` is not subscribed.
#[inline]
pub fn intercept_s2c_frame(peer_id: u32, frame: &[u8]) -> InterceptedPacket {
    let Some(&opcode) = frame.first() else {
        return InterceptedPacket::Allow;
    };
    if !has_s2c_packet_hook(opcode) {
        return InterceptedPacket::Allow;
    }
    intercept_s2c_frame_slow(peer_id, opcode, frame)
}

#[cold]
fn intercept_s2c_frame_slow(peer_id: u32, opcode: u8, frame: &[u8]) -> InterceptedPacket {
    let tables = needs_bitstream_tables(opcode)
        .then(active_mod_packet_tables)
        .flatten();
    let tables_ref = tables.as_deref();
    let Ok((decoded_op, mut bin)) =
        mod_packets::decode_s2c_frame_to_bin_with_tables(frame, tables_ref)
    else {
        return InterceptedPacket::Allow;
    };
    debug_assert_eq!(decoded_op, opcode);
    let verdict =
        crate::mods::dispatch_packet_hook(PacketDirection::S2C, peer_id, opcode, &mut bin);
    finalize_s2c_verdict(opcode, verdict, &bin, tables_ref)
}

/// Isolated-manager variant of [`intercept_s2c_frame`] without `.txt` bitstream tables.
#[inline]
pub fn intercept_s2c_frame_with(
    manager: &mut ModManager,
    mask: &AtomicOpcodeMask,
    peer_id: u32,
    frame: &[u8],
) -> InterceptedPacket {
    intercept_s2c_frame_with_tables(manager, mask, peer_id, frame, None)
}

/// Isolated-manager variant of [`intercept_s2c_frame`] with optional host `.txt` bitstream tables
/// (`0x9C`/`0x9D`, `0xAC`, `0xA8`, `0xAA`) for deterministic tests.
#[inline]
pub fn intercept_s2c_frame_with_tables(
    manager: &mut ModManager,
    mask: &AtomicOpcodeMask,
    peer_id: u32,
    frame: &[u8],
    tables: Option<&dyn ModPacketTables>,
) -> InterceptedPacket {
    let Some(&opcode) = frame.first() else {
        return InterceptedPacket::Allow;
    };
    if !mask.contains(opcode) {
        return InterceptedPacket::Allow;
    }
    let active_tables = if needs_bitstream_tables(opcode) {
        tables
    } else {
        None
    };
    let Ok((decoded_op, mut bin)) =
        mod_packets::decode_s2c_frame_to_bin_with_tables(frame, active_tables)
    else {
        return InterceptedPacket::Allow;
    };
    debug_assert_eq!(decoded_op, opcode);
    let verdict = manager.dispatch_packet(PacketDirection::S2C, peer_id, opcode, &mut bin);
    finalize_s2c_verdict(opcode, verdict, &bin, active_tables)
}

fn finalize_s2c_verdict(
    opcode: u8,
    verdict: PacketVerdict,
    bin: &[u8],
    tables: Option<&dyn ModPacketTables>,
) -> InterceptedPacket {
    match verdict {
        PacketVerdict::Allow => InterceptedPacket::Allow,
        PacketVerdict::Block => InterceptedPacket::Block,
        PacketVerdict::Modify => {
            match mod_packets::encode_s2c_bytes_from_bin_with_tables(bin, tables) {
                Ok((_, bytes)) => InterceptedPacket::Modify(bytes),
                Err(err) => {
                    eprintln!(
                        "d2r-client mod-packets: invalid modified S2C 0x{opcode:02X} binary payload ({err}); keeping original"
                    );
                    InterceptedPacket::Allow
                }
            }
        }
    }
}

/// On-demand C2S decoded packet hook for a typed [`ClientMessage`] against the process-wide
/// client [`ModManager`].
///
/// Short-circuits in ~1 ns with zero allocations when `message.opcode()` is not subscribed.
#[inline]
pub fn intercept_c2s_message(peer_id: u32, message: &ClientMessage) -> InterceptedClientMessage {
    let opcode = message.opcode();
    if !has_c2s_packet_hook(opcode) {
        return InterceptedClientMessage::Allow;
    }
    intercept_c2s_message_slow(peer_id, opcode, message)
}

#[cold]
fn intercept_c2s_message_slow(
    peer_id: u32,
    opcode: u8,
    message: &ClientMessage,
) -> InterceptedClientMessage {
    let raw = message.encode();
    let Ok((decoded_op, mut bin)) = mod_packets::decode_c2s_frame_to_bin(&raw) else {
        return InterceptedClientMessage::Allow;
    };
    debug_assert_eq!(decoded_op, opcode);
    let verdict =
        crate::mods::dispatch_packet_hook(PacketDirection::C2S, peer_id, opcode, &mut bin);
    finalize_c2s_verdict(opcode, verdict, bin)
}

/// Isolated-manager variant of [`intercept_c2s_message`] for deterministic tests.
#[inline]
pub fn intercept_c2s_message_with(
    manager: &mut ModManager,
    mask: &AtomicOpcodeMask,
    peer_id: u32,
    message: &ClientMessage,
) -> InterceptedClientMessage {
    let opcode = message.opcode();
    if !mask.contains(opcode) {
        return InterceptedClientMessage::Allow;
    }
    let raw = message.encode();
    let Ok((decoded_op, mut bin)) = mod_packets::decode_c2s_frame_to_bin(&raw) else {
        return InterceptedClientMessage::Allow;
    };
    debug_assert_eq!(decoded_op, opcode);
    let verdict = manager.dispatch_packet(PacketDirection::C2S, peer_id, opcode, &mut bin);
    finalize_c2s_verdict(opcode, verdict, bin)
}

fn finalize_c2s_verdict(
    opcode: u8,
    verdict: PacketVerdict,
    bin: Vec<u8>,
) -> InterceptedClientMessage {
    match verdict {
        PacketVerdict::Allow => InterceptedClientMessage::Allow,
        PacketVerdict::Block => InterceptedClientMessage::Block,
        PacketVerdict::Modify => match mod_packets::encode_c2s_bytes_from_bin(&bin) {
            Ok((mutated_op, _wire)) => {
                if d2_gs::d2gs::CLIENT_NEVER_SEND.contains(&mutated_op) {
                    eprintln!(
                        "d2r-client mod-packets: modified C2S 0x{opcode:02X} produced forbidden opcode 0x{mutated_op:02X}; keeping original"
                    );
                    InterceptedClientMessage::Allow
                } else {
                    InterceptedClientMessage::Modify(bin)
                }
            }
            Err(err) => {
                eprintln!(
                    "d2r-client mod-packets: invalid modified C2S 0x{opcode:02X} binary payload ({err}); keeping original"
                );
                InterceptedClientMessage::Allow
            }
        },
    }
}

/// Sends a typed [`ClientMessage`] through the lock-free C2S packet hook gate.
///
/// Returns `Ok(true)` if a packet was written to `session`, or `Ok(false)` if a mod returned
/// [`PacketVerdict::Block`].
#[inline]
pub fn send_c2s_message_hooked(
    session: &mut Session,
    peer_id: u32,
    message: &ClientMessage,
) -> io::Result<bool> {
    match intercept_c2s_message(peer_id, message) {
        InterceptedClientMessage::Allow => session.send_message(message).map(|()| true),
        InterceptedClientMessage::Block => Ok(false),
        InterceptedClientMessage::Modify(mutated_bin) => {
            session.send_c2s_bin(&mutated_bin).map(|()| true)
        }
    }
}

/// Sends a [`MoveCommand`] through the lock-free C2S packet hook gate.
///
/// Unsubscribed movement opcodes hit a single relaxed atomic bit test and go straight to
/// [`Session::send_move`] with zero allocations.
#[inline]
pub fn send_move_hooked(
    session: &mut Session,
    peer_id: u32,
    command: &MoveCommand,
) -> io::Result<bool> {
    if !has_c2s_packet_hook(command.opcode()) {
        return session.send_move(command).map(|()| true);
    }
    let wrapped = ClientMessage::Move(*command);
    match intercept_c2s_message_slow(peer_id, command.opcode(), &wrapped) {
        InterceptedClientMessage::Allow => session.send_move(command).map(|()| true),
        InterceptedClientMessage::Block => Ok(false),
        InterceptedClientMessage::Modify(mutated_bin) => {
            session.send_c2s_bin(&mutated_bin).map(|()| true)
        }
    }
}

/// Sends a [`CastCommand`] through the lock-free C2S packet hook gate.
///
/// Unsubscribed cast opcodes hit a single relaxed atomic bit test and go straight to
/// [`Session::send_cast`] with zero allocations.
#[inline]
pub fn send_cast_hooked(
    session: &mut Session,
    peer_id: u32,
    command: &CastCommand,
) -> io::Result<bool> {
    if !has_c2s_packet_hook(command.opcode()) {
        return session.send_cast(command).map(|()| true);
    }
    let wrapped = ClientMessage::Cast(*command);
    match intercept_c2s_message_slow(peer_id, command.opcode(), &wrapped) {
        InterceptedClientMessage::Allow => session.send_cast(command).map(|()| true),
        InterceptedClientMessage::Block => Ok(false),
        InterceptedClientMessage::Modify(mutated_bin) => {
            session.send_c2s_bin(&mutated_bin).map(|()| true)
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Native C2S 0xE8 difficulty scaling routing vs 1.14d chat fallback
// ---------------------------------------------------------------------------

/// Wire route selected for a player difficulty-scaling request (`/players 1..8` or automatic).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DifficultyScalingRoute {
    /// Native D2R C2S `0xE8` packet (`Session::send_difficulty_scaling`).
    NativePacket(Option<u8>),
    /// Legacy 1.14d fallback via C2S `0x15` `/players ...` chat command.
    LegacyChat,
}

/// Selects native C2S `0xE8` when `CAP_DIFFICULTY_SCALING` is negotiated on the active D2R
/// profile, or legacy C2S `0x15` `/players` chat on 1.14d servers.
#[inline]
pub fn route_difficulty_scaling(
    profile: Option<Profile>,
    custom: Option<u8>,
) -> DifficultyScalingRoute {
    if profile.is_some_and(|p| p.supports(CAP_DIFFICULTY_SCALING)) {
        DifficultyScalingRoute::NativePacket(custom)
    } else {
        DifficultyScalingRoute::LegacyChat
    }
}

// ---------------------------------------------------------------------------
// 3. Client 0xEC corpse transport codec & state bridge (`ragdoll-physics`)
// ---------------------------------------------------------------------------

/// Mod identifier owning the dynamic `0xEC` corpse transport channel.
pub const RAGDOLL_MOD_ID: &str = "ragdoll-physics";

/// S2C sub-opcode `0x01`: `[0x01][unit_id: u32 LE][impulse_kind: u8][flight_ticks: u16 LE]`.
pub const SUB_OP_CORPSE_AIRBORNE: u8 = 0x01;
/// S2C sub-opcode `0x02`: `[0x02][unit_id: u32 LE][x: i32 LE][y: i32 LE]`.
pub const SUB_OP_CORPSE_LANDED: u8 = 0x02;
/// C2S sub-opcode `0x03`: `[0x03][unit_id: u32 LE][target_x: i32 LE][target_y: i32 LE][flight_ticks: u16 LE]`.
pub const SUB_OP_REQUEST_CORPSE_TRANSPORT: u8 = 0x03;

/// Maximum client-requested flight duration (ticks) accepted by the server companion.
pub const MAX_CLIENT_FLIGHT_TICKS: u16 = 75;

const MAX_PENDING_CORPSE_EVENTS: usize = 512;

/// Impulse category carried by `0x01 CorpseAirborne`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CorpseImpulseKind {
    Whirlwind = 1,
    Tornado = 2,
    Blast = 3,
}

impl CorpseImpulseKind {
    pub const fn from_wire(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Whirlwind),
            2 => Some(Self::Tornado),
            3 => Some(Self::Blast),
            _ => None,
        }
    }

    pub const fn to_wire(self) -> u8 {
        self as u8
    }
}

/// Decoded S2C `0x01 CorpseAirborne` payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CorpseAirborneEvent {
    pub unit_id: u32,
    pub impulse_kind: CorpseImpulseKind,
    pub flight_ticks: u16,
}

/// Decoded S2C `0x02 CorpseLanded` payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CorpseLandedEvent {
    pub unit_id: u32,
    pub x: i32,
    pub y: i32,
}

/// Outbound C2S `0x03 RequestCorpseTransport` payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestCorpseTransport {
    pub unit_id: u32,
    pub target_x: i32,
    pub target_y: i32,
    pub flight_ticks: u16,
}

/// Decoded S2C message on the `ragdoll-physics` dynamic `0xEC` channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CorpseTransportS2c {
    Airborne(CorpseAirborneEvent),
    Landed(CorpseLandedEvent),
}

/// Encodes `0x01 CorpseAirborne` into its 8-byte wire payload.
pub fn encode_corpse_airborne(ev: CorpseAirborneEvent) -> [u8; 8] {
    let mut out = [0u8; 8];
    out[0] = SUB_OP_CORPSE_AIRBORNE;
    out[1..5].copy_from_slice(&ev.unit_id.to_le_bytes());
    out[5] = ev.impulse_kind.to_wire();
    out[6..8].copy_from_slice(&ev.flight_ticks.to_le_bytes());
    out
}

/// Encodes `0x02 CorpseLanded` into its 13-byte wire payload.
pub fn encode_corpse_landed(ev: CorpseLandedEvent) -> [u8; 13] {
    let mut out = [0u8; 13];
    out[0] = SUB_OP_CORPSE_LANDED;
    out[1..5].copy_from_slice(&ev.unit_id.to_le_bytes());
    out[5..9].copy_from_slice(&ev.x.to_le_bytes());
    out[9..13].copy_from_slice(&ev.y.to_le_bytes());
    out
}

/// Encodes `0x03 RequestCorpseTransport` into its 15-byte wire payload.
pub fn encode_request_corpse_transport(req: RequestCorpseTransport) -> [u8; 15] {
    let mut out = [0u8; 15];
    out[0] = SUB_OP_REQUEST_CORPSE_TRANSPORT;
    out[1..5].copy_from_slice(&req.unit_id.to_le_bytes());
    out[5..9].copy_from_slice(&req.target_x.to_le_bytes());
    out[9..13].copy_from_slice(&req.target_y.to_le_bytes());
    out[13..15].copy_from_slice(&req.flight_ticks.to_le_bytes());
    out
}

fn skill_impulse_kind(skill: u16, is_whirlwind: impl Fn(u16) -> bool) -> CorpseImpulseKind {
    if is_whirlwind(skill) { CorpseImpulseKind::Whirlwind } else { CorpseImpulseKind::Tornado }
}

/// Decodes a `ragdoll-physics` S2C `0xEC` payload (`0x01 CorpseAirborne` / `CorpseGrab`,
/// `0x02 CorpseLanded` / `CorpseLaunch`, or `0x03 CorpseLand`) into the client hover/position
/// bridge event.
pub fn decode_corpse_transport_s2c(payload: &[u8]) -> Result<CorpseTransportS2c, String> {
    let Some(&sub_op) = payload.first() else {
        return Err("empty ragdoll-physics 0xEC payload".to_owned());
    };
    match (sub_op, payload.len()) {
        (SUB_OP_CORPSE_AIRBORNE, 8) => {
            let unit_id = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
            let impulse_kind = CorpseImpulseKind::from_wire(payload[5])
                .ok_or_else(|| format!("unknown CorpseAirborne impulse_kind {}", payload[5]))?;
            let flight_ticks = u16::from_le_bytes([payload[6], payload[7]]);
            Ok(CorpseTransportS2c::Airborne(CorpseAirborneEvent {
                unit_id,
                impulse_kind,
                flight_ticks,
            }))
        }
        (SUB_OP_CORPSE_AIRBORNE, 15) => {
            let unit_id = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
            let skill_id = u16::from_le_bytes([payload[9], payload[10]]);
            let impulse_kind = skill_impulse_kind(skill_id, crate::casts::is_whirlwind_skill);
            Ok(CorpseTransportS2c::Airborne(CorpseAirborneEvent {
                unit_id,
                impulse_kind,
                flight_ticks: 50,
            }))
        }
        (SUB_OP_CORPSE_AIRBORNE, len) => Err(format!(
            "CorpseAirborne/CorpseGrab (0x01) expects 8 or 15 bytes, got {len}"
        )),
        (SUB_OP_CORPSE_LANDED, 13) => {
            let unit_id = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
            let x = i32::from_le_bytes([payload[5], payload[6], payload[7], payload[8]]);
            let y = i32::from_le_bytes([payload[9], payload[10], payload[11], payload[12]]);
            Ok(CorpseTransportS2c::Landed(CorpseLandedEvent {
                unit_id,
                x,
                y,
            }))
        }
        (SUB_OP_CORPSE_LANDED, 15) => {
            let unit_id = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
            let origin_x = f32::from_le_bytes([payload[5], payload[6], payload[7], payload[8]]);
            let origin_y = f32::from_le_bytes([payload[9], payload[10], payload[11], payload[12]]);
            if !origin_x.is_finite() || !origin_y.is_finite() {
                return Err("CorpseLaunch (0x02) contains non-finite coordinates".to_owned());
            }
            Ok(CorpseTransportS2c::Airborne(CorpseAirborneEvent {
                unit_id,
                impulse_kind: CorpseImpulseKind::Blast,
                flight_ticks: 16,
            }))
        }
        (SUB_OP_CORPSE_LANDED, len) => Err(format!(
            "CorpseLanded/CorpseLaunch (0x02) expects 13 or 15 bytes, got {len}"
        )),
        (0x03, 13) => {
            let unit_id = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
            let target_x = f32::from_le_bytes([payload[5], payload[6], payload[7], payload[8]]);
            let target_y = f32::from_le_bytes([payload[9], payload[10], payload[11], payload[12]]);
            if !target_x.is_finite() || !target_y.is_finite() {
                return Err("CorpseLand (0x03) contains non-finite coordinates".to_owned());
            }
            Ok(CorpseTransportS2c::Landed(CorpseLandedEvent {
                unit_id,
                x: target_x.round() as i32,
                y: target_y.round() as i32,
            }))
        }
        (other, _) => Err(format!(
            "unknown ragdoll-physics S2C sub-opcode 0x{other:02X}"
        )),
    }
}

/// Decodes a `0x03 RequestCorpseTransport` C2S payload.
pub fn decode_request_corpse_transport(payload: &[u8]) -> Result<RequestCorpseTransport, String> {
    if payload.len() != 15 {
        return Err(format!(
            "RequestCorpseTransport (0x03) expects 15 bytes, got {}",
            payload.len()
        ));
    }
    if payload[0] != SUB_OP_REQUEST_CORPSE_TRANSPORT {
        return Err(format!(
            "expected RequestCorpseTransport sub-opcode 0x03, got 0x{:02X}",
            payload[0]
        ));
    }
    let unit_id = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
    let target_x = i32::from_le_bytes([payload[5], payload[6], payload[7], payload[8]]);
    let target_y = i32::from_le_bytes([payload[9], payload[10], payload[11], payload[12]]);
    let flight_ticks = u16::from_le_bytes([payload[13], payload[14]]);
    Ok(RequestCorpseTransport {
        unit_id,
        target_x,
        target_y,
        flight_ticks,
    })
}

#[derive(Clone, Copy, Debug)]
struct AirborneRecord {
    event: CorpseAirborneEvent,
    /// Pre-airborne `CorpsePresentation::no_select` state, restored on landing so server
    /// `corpse_noselect` / `redeemed` flags are never cleared by ragdoll landing.
    saved_no_select: bool,
}

#[derive(Default)]
struct CorpseTransportInner {
    airborne: HashMap<u32, AirborneRecord>,
    pending_events: VecDeque<CorpseTransportS2c>,
}

/// Session-scoped client corpse transport store tracking airborne corpses, suppressing hover/click
/// while in flight, updating client corpse coordinates on landing, and publishing events for
/// `RagdollWorld` convergence.
pub struct ClientCorpseTransportStore {
    has_airborne: AtomicBool,
    revision: AtomicU64,
    inner: Mutex<CorpseTransportInner>,
}

impl Default for ClientCorpseTransportStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientCorpseTransportStore {
    pub fn new() -> Self {
        Self {
            has_airborne: AtomicBool::new(false),
            revision: AtomicU64::new(0),
            inner: Mutex::new(CorpseTransportInner {
                airborne: HashMap::new(),
                pending_events: VecDeque::new(),
            }),
        }
    }

    /// Monotonic revision bumped whenever airborne membership or landing state changes.
    #[inline]
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    /// Lock-free fast check: returns `false` immediately when no corpses are airborne.
    #[inline]
    pub fn has_any_airborne(&self) -> bool {
        self.has_airborne.load(Ordering::Relaxed)
    }

    /// Returns `true` if `unit_id` is currently marked airborne by S2C `0x01 CorpseAirborne`.
    #[inline]
    pub fn is_airborne(&self, unit_id: u32) -> bool {
        if !self.has_any_airborne() {
            return false;
        }
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .airborne
            .contains_key(&unit_id)
    }

    /// Returns the active [`CorpseAirborneEvent`] for `unit_id`, if currently airborne.
    pub fn airborne_event(&self, unit_id: u32) -> Option<CorpseAirborneEvent> {
        if !self.has_any_airborne() {
            return None;
        }
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .airborne
            .get(&unit_id)
            .map(|rec| rec.event)
    }

    /// Number of currently airborne corpses.
    pub fn airborne_count(&self) -> usize {
        if !self.has_any_airborne() {
            return 0;
        }
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .airborne
            .len()
    }

    /// Applies one decoded S2C corpse transport event to `world` and records it for consumers.
    pub fn apply_s2c(&self, world: &mut ClientWorld, event: CorpseTransportS2c) {
        match event {
            CorpseTransportS2c::Airborne(ev) => {
                let unit_id = ServerUnitId(ev.unit_id);
                let unit_info = world
                    .monsters
                    .get(unit_id)
                    .filter(|u| !u.alive())
                    .map(|u| (u.spawn, u.corpse_presentation));
                {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    let saved_no_select = st
                        .airborne
                        .get(&ev.unit_id)
                        .map(|existing| existing.saved_no_select)
                        .unwrap_or_else(|| unit_info.is_some_and(|(_, p)| p.no_select));
                    st.airborne.insert(
                        ev.unit_id,
                        AirborneRecord {
                            event: ev,
                            saved_no_select,
                        },
                    );
                    push_bounded_event(&mut st.pending_events, event);
                    self.has_airborne.store(true, Ordering::Release);
                }
                if let Some((spawn, pres)) = unit_info {
                    world.monsters.apply_corpse_presentation(
                        unit_id,
                        spawn,
                        CorpsePresentation {
                            hidden: pres.hidden,
                            no_select: true,
                        },
                    );
                }
                self.revision.fetch_add(1, Ordering::Release);
                emit_corpse_transport_hook(event);
            }
            CorpseTransportS2c::Landed(ev) => {
                let saved_no_select = {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    let prev = st
                        .airborne
                        .remove(&ev.unit_id)
                        .map_or(false, |rec| rec.saved_no_select);
                    self.has_airborne
                        .store(!st.airborne.is_empty(), Ordering::Release);
                    push_bounded_event(&mut st.pending_events, event);
                    prev
                };
                let unit_id = ServerUnitId(ev.unit_id);
                let dead_unit = world
                    .monsters
                    .get(unit_id)
                    .filter(|u| !u.alive())
                    .map(|u| (u.spawn, u.corpse_presentation));
                if let Some((spawn, pres)) = dead_unit {
                    let landed_pos = Position {
                        x: ev.x.clamp(0, i32::from(u16::MAX)) as u16,
                        y: ev.y.clamp(0, i32::from(u16::MAX)) as u16,
                    };
                    world.monsters.apply_position(unit_id, landed_pos);
                    world.monsters.apply_corpse_presentation(
                        unit_id,
                        spawn,
                        CorpsePresentation {
                            hidden: pres.hidden,
                            no_select: saved_no_select,
                        },
                    );
                }
                self.revision.fetch_add(1, Ordering::Release);
                emit_corpse_transport_hook(event);
            }
        }
    }

    /// Decodes a raw `ragdoll-physics` S2C `0xEC` payload and applies it to `world`.
    pub fn handle_s2c_payload(
        &self,
        world: &mut ClientWorld,
        payload: &[u8],
    ) -> Result<CorpseTransportS2c, String> {
        let event = decode_corpse_transport_s2c(payload)?;
        self.apply_s2c(world, event);
        Ok(event)
    }

    /// Drains all buffered [`CorpseTransportS2c`] events in FIFO order so `RagdollWorld` can
    /// apply airborne impulses and smoothly converge onto authoritative landed coordinates.
    pub fn drain_events(&self) -> Vec<CorpseTransportS2c> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.pending_events.drain(..).collect()
    }

    /// Removes `unit_id` from the airborne table (e.g. on `0x0A` removal or live respawn).
    #[inline]
    pub fn prune_unit(&self, unit_id: u32) {
        if !self.has_any_airborne() {
            return;
        }
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if st.airborne.remove(&unit_id).is_some() {
            self.has_airborne
                .store(!st.airborne.is_empty(), Ordering::Release);
            self.revision.fetch_add(1, Ordering::Release);
        }
    }

    /// Clears all airborne state and pending events (called on act change or session teardown).
    pub fn clear(&self) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !st.airborne.is_empty() || !st.pending_events.is_empty() {
            st.airborne.clear();
            st.pending_events.clear();
            self.has_airborne.store(false, Ordering::Release);
            self.revision.fetch_add(1, Ordering::Release);
        }
    }
}

fn push_bounded_event(queue: &mut VecDeque<CorpseTransportS2c>, event: CorpseTransportS2c) {
    if queue.len() >= MAX_PENDING_CORPSE_EVENTS {
        queue.pop_front();
    }
    queue.push_back(event);
}

fn emit_corpse_transport_hook(event: CorpseTransportS2c) {
    if !d2_mod::has_global_hooks() {
        return;
    }
    let hooks = d2_mod::global_hooks();
    match event {
        CorpseTransportS2c::Airborne(ev) => {
            const HOOK_ID: &str = "mod:ragdoll-physics.corpse_airborne";
            if hooks.has_hooks(HOOK_ID) {
                let mut payload = serde_json::json!({
                    "unit_id": ev.unit_id,
                    "impulse_kind": ev.impulse_kind.to_wire(),
                    "flight_ticks": ev.flight_ticks,
                });
                let report = hooks.dispatch_json(HOOK_ID, &mut payload);
                crate::mods::record_dispatch_errors(&report);
            }
        }
        CorpseTransportS2c::Landed(ev) => {
            const HOOK_ID: &str = "mod:ragdoll-physics.corpse_landed";
            if hooks.has_hooks(HOOK_ID) {
                let mut payload = serde_json::json!({
                    "unit_id": ev.unit_id,
                    "x": ev.x,
                    "y": ev.y,
                });
                let report = hooks.dispatch_json(HOOK_ID, &mut payload);
                crate::mods::record_dispatch_errors(&report);
            }
        }
    }
}

/// Sends a C2S `0x03 RequestCorpseTransport` message on `sender`'s negotiated `ragdoll-physics`
/// `0xEC` channel.
pub fn request_corpse_transport_on(
    sender: &dyn ModNetSender,
    mut req: RequestCorpseTransport,
) -> Result<(), String> {
    let channel_id = sender
        .channel_for_mod(RAGDOLL_MOD_ID)
        .ok_or_else(|| format!("'{RAGDOLL_MOD_ID}' channel is not assigned in this session"))?;
    req.flight_ticks = req.flight_ticks.min(MAX_CLIENT_FLIGHT_TICKS);
    let payload = encode_request_corpse_transport(req);
    sender.send_mod_message(ModNetTarget::Server, channel_id, &payload)
}

/// Sends a C2S `0x03 RequestCorpseTransport` message via the process-wide [`crate::play::mod_net::global_sender`].
pub fn request_corpse_transport(req: RequestCorpseTransport) -> Result<(), String> {
    let sender = crate::play::mod_net::global_sender();
    request_corpse_transport_on(sender.as_ref(), req)
}

static GLOBAL_CORPSE_TRANSPORT: OnceLock<Arc<ClientCorpseTransportStore>> = OnceLock::new();

/// Process-wide client corpse transport store bound to the active game session.
pub fn global_corpse_transport() -> Arc<ClientCorpseTransportStore> {
    Arc::clone(GLOBAL_CORPSE_TRANSPORT.get_or_init(|| Arc::new(ClientCorpseTransportStore::new())))
}

/// Handles one inbound `ragdoll-physics` S2C `0xEC` payload on the process-wide store.
pub fn handle_ragdoll_s2c_payload(world: &mut ClientWorld, payload: &[u8]) {
    // S2C 0x04 GrabRelease (5 or 9 bytes) is handled directly by `mods/ragdoll-physics/client.wasm`;
    // the corpse remains in flight until authoritative 0x03 CorpseLand arrives.
    if payload.first() == Some(&0x04) && matches!(payload.len(), 5 | 9) {
        return;
    }
    if let Err(err) = global_corpse_transport().handle_s2c_payload(world, payload) {
        eprintln!("d2r-client mod-net: invalid ragdoll-physics S2C payload: {err}");
    }
}

/// Drains buffered `CorpseAirborne` / `CorpseLanded` events from the process-wide store.
pub fn drain_corpse_transport_events() -> Vec<CorpseTransportS2c> {
    global_corpse_transport().drain_events()
}

/// Returns `true` if `unit_id` is currently airborne in the active client session
/// (either tracked by S2C `0x01 CorpseAirborne` or currently in flight inside `RagdollWorld`).
#[inline]
pub fn is_corpse_airborne(unit_id: u32) -> bool {
    global_corpse_transport().is_airborne(unit_id)
        || crate::mods::ragdoll_physics::is_corpse_airborne(u64::from(unit_id))
}

/// Keeps airborne corpse tracking aligned with world lifecycle events (`ActLoaded`, monster removal,
/// and live monster respawns). Fast-paths when no corpses are airborne.
#[inline]
pub fn observe_world_event(event: &WorldEvent) {
    let store = global_corpse_transport();
    match event {
        WorldEvent::ActLoaded { .. } | WorldEvent::UnloadComplete => {
            store.clear();
            global_world_bridge().clear();
        }
        WorldEvent::Monster(MonsterPacket::Removed { unit })
            if unit.unit_type == UNIT_MONSTER && store.has_any_airborne() =>
        {
            store.prune_unit(unit.id.0);
        }
        WorldEvent::Monster(MonsterPacket::Assign(assign))
            if assign.mode() != mode::DEAD
                && assign.mode() != mode::DEATH
                && store.has_any_airborne() =>
        {
            store.prune_unit(assign.id.0);
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// 4. Client-side ModWorldBridge snapshot provider
// ---------------------------------------------------------------------------

fn monster_rarity_code(rank: Option<MonsterRank>) -> u8 {
    match rank {
        Some(MonsterRank::Normal) | None => 0,
        Some(MonsterRank::Champion) => 1,
        Some(MonsterRank::Unique) => 2,
        Some(MonsterRank::SuperUnique) => 3,
        Some(MonsterRank::Minion) => 4,
    }
}

/// Builds a deterministic `Vec<WorldUnitSnapshot>` (sorted by `unit_id`) from the client's
/// live [`MonsterRegistry`] and [`ClientCorpseTransportStore`].
pub fn snapshot_monsters_and_corpses(
    monsters: &MonsterRegistry,
    transport: &ClientCorpseTransportStore,
) -> Vec<WorldUnitSnapshot> {
    let mut out: Vec<WorldUnitSnapshot> = monsters
        .units()
        .map(|u| {
            let alive = u.alive();
            let is_corpse = u.mode == mode::DEAD;
            WorldUnitSnapshot {
                unit_id: u.id.0,
                class_id: u.class.class.0,
                x: i32::from(u.position.x),
                y: i32::from(u.position.y),
                hp: if alive { i32::from(u.life.0) } else { 0 },
                alive,
                is_corpse,
                airborne: is_corpse && transport.is_airborne(u.id.0),
                rarity: monster_rarity_code(u.rank()),
            }
        })
        .collect();
    out.sort_by_key(|u| u.unit_id);
    out
}

/// Thread-safe client-side [`ModWorldBridge`] snapshot provider exposing live monsters and corpses
/// (including `airborne` state) to client mods via `query_monsters_and_corpses`.
pub struct ClientModWorldBridge {
    transport: Arc<ClientCorpseTransportStore>,
    snapshot: RwLock<Vec<WorldUnitSnapshot>>,
    last_monster_rev: AtomicU64,
    last_transport_rev: AtomicU64,
    initialized: AtomicBool,
    session_policy: AtomicU8,
}

fn policy_code(policy: SessionPolicy) -> u8 {
    match policy {
        SessionPolicy::SinglePlayer => 1,
        SessionPolicy::LanHost => 2,
        SessionPolicy::ServerManaged => 0,
    }
}

impl ClientModWorldBridge {
    pub fn new(transport: Arc<ClientCorpseTransportStore>) -> Self {
        Self {
            transport,
            snapshot: RwLock::new(Vec::new()),
            last_monster_rev: AtomicU64::new(0),
            last_transport_rev: AtomicU64::new(0),
            initialized: AtomicBool::new(false),
            session_policy: AtomicU8::new(policy_code(SessionPolicy::ServerManaged)),
        }
    }

    /// Records who owns the live session; only the session start sets a player-owned policy, and teardown resets it.
    pub fn set_session_policy(&self, policy: SessionPolicy) {
        self.session_policy.store(policy_code(policy), Ordering::Release);
    }

    /// Refreshes the cached snapshot from `monsters` only when either the monster registry revision
    /// or the corpse transport revision has advanced.
    pub fn update_from_monsters(&self, monsters: &MonsterRegistry) {
        let m_rev = monsters.revision();
        let t_rev = self.transport.revision();
        if self.initialized.load(Ordering::Acquire)
            && self.last_monster_rev.load(Ordering::Relaxed) == m_rev
            && self.last_transport_rev.load(Ordering::Relaxed) == t_rev
        {
            return;
        }
        let next = snapshot_monsters_and_corpses(monsters, &self.transport);
        *self.snapshot.write().unwrap_or_else(|e| e.into_inner()) = next;
        self.last_monster_rev.store(m_rev, Ordering::Relaxed);
        self.last_transport_rev.store(t_rev, Ordering::Relaxed);
        self.initialized.store(true, Ordering::Release);
    }

    /// Session teardown: drops the cached snapshot and falls back to [`SessionPolicy::ServerManaged`].
    pub fn end_session(&self) {
        self.clear();
        self.set_session_policy(SessionPolicy::ServerManaged);
    }

    /// Clears the cached snapshot on act change or session teardown.
    pub fn clear(&self) {
        if !self.initialized.load(Ordering::Acquire) {
            return;
        }
        self.snapshot
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.initialized.store(false, Ordering::Release);
    }
}

impl ModWorldBridge for ClientModWorldBridge {
    fn query_monsters_and_corpses(&self) -> Result<Vec<WorldUnitSnapshot>, String> {
        Ok(self
            .snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone())
    }

    fn session_policy(&self) -> SessionPolicy {
        match self.session_policy.load(Ordering::Acquire) {
            1 => SessionPolicy::SinglePlayer,
            2 => SessionPolicy::LanHost,
            _ => SessionPolicy::ServerManaged,
        }
    }

    fn set_corpse_airborne(&self, _unit_id: u32, _airborne: bool) -> Result<bool, String> {
        Err(
            "client ModWorldBridge is read-only; corpse airborne state is server-authoritative"
                .to_owned(),
        )
    }

    fn land_corpse(
        &self,
        _unit_id: u32,
        _target_x: i32,
        _target_y: i32,
    ) -> Result<Option<(i32, i32)>, String> {
        Err(
            "client ModWorldBridge is read-only; send 0x03 RequestCorpseTransport to the server"
                .to_owned(),
        )
    }
}

static GLOBAL_WORLD_BRIDGE: OnceLock<Arc<ClientModWorldBridge>> = OnceLock::new();

/// Process-wide client [`ClientModWorldBridge`] installed on [`ModManager`].
pub fn global_world_bridge() -> Arc<ClientModWorldBridge> {
    Arc::clone(
        GLOBAL_WORLD_BRIDGE
            .get_or_init(|| Arc::new(ClientModWorldBridge::new(global_corpse_transport()))),
    )
}

/// Refreshes the process-wide client [`ModWorldBridge`] snapshot when active mods are present.
///
/// Unmodded sessions skip immediately with zero locks or allocations.
#[inline]
pub fn sync_world_snapshot(monsters: &MonsterRegistry) {
    if !crate::mods::has_active_mods() && !global_corpse_transport().has_any_airborne() {
        return;
    }
    global_world_bridge().update_from_monsters(monsters);
}

/// Clears session-scoped corpse transport state, packet tables, and cached world bridge snapshots
/// on disconnect.
pub fn clear_session_bridge_state() {
    global_corpse_transport().clear();
    global_world_bridge().end_session();
    clear_mod_packet_tables();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;
    use std::thread;
    use std::time::Duration;

    use d2_gs::d2gs_messages::ServerMessage;
    use d2_gs::d2r::{
        ALL_CAPABILITIES, REQUIRED_CAPABILITIES, decode_difficulty_scaling_request,
        negotiate_server,
    };
    use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket};
    use d2_gs::skill_casts::CastPacket;
    use d2_mod::{HookRegistry, ModContext, ModPlugin, ModResult, PluginMetadata};

    use crate::play::mod_net::{ClientModNetSender, ModNetSessionGuard};
    use crate::wire::Wire;
    use crate::wire::chat_input::PlayersScaling;

    fn isolated_bridge() -> ClientModWorldBridge {
        ClientModWorldBridge::new(Arc::new(ClientCorpseTransportStore::new()))
    }

    #[test]
    fn a_custom_whirlwind_row_launches_corpses_as_whirlwind() {
        let mut t = String::from("skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tsrvdofunc\n");
        for id in 0..=724u16 {
            let func = if id == 724 { "76" } else { "" };
            t.push_str(&format!("s{id}\t{id}\t1\t0\t0\t0\t0\t0\t0\t{func}\n"));
        }
        let costs = crate::casts::SkillCosts::parse(&t).unwrap();
        let kind = |skill| skill_impulse_kind(skill, |s| costs.is_whirlwind(s));
        assert_eq!(kind(724), CorpseImpulseKind::Whirlwind);
        assert_eq!(kind(151), CorpseImpulseKind::Tornado);
        assert_eq!(kind(1), CorpseImpulseKind::Tornado);
    }

    #[test]
    fn client_bridge_session_policy_fails_closed_until_the_session_names_its_owner() {
        let bridge = isolated_bridge();
        assert_eq!(bridge.session_policy(), SessionPolicy::ServerManaged, "default is server-managed");
        for policy in [SessionPolicy::SinglePlayer, SessionPolicy::LanHost] {
            bridge.set_session_policy(policy);
            assert_eq!(bridge.session_policy(), policy);
            bridge.clear();
            assert_eq!(bridge.session_policy(), policy, "an act change keeps the session owner");
            bridge.end_session();
            assert_eq!(bridge.session_policy(), SessionPolicy::ServerManaged, "disconnect resets to server-managed");
        }
    }

    struct PacketHookTestPlugin {
        id: &'static str,
        c2s_ops: OpcodeMask,
        s2c_ops: OpcodeMask,
        calls: Arc<AtomicUsize>,
        mode: HookBehavior,
    }

    #[derive(Clone, Copy)]
    enum HookBehavior {
        Allow,
        Block,
        ModifyWalkX(u16),
        ModifyHitLife(u8),
    }

    impl ModPlugin for PacketHookTestPlugin {
        fn metadata(&self) -> PluginMetadata {
            PluginMetadata::new(self.id, self.id, "1.0.0")
        }

        fn on_enable(&mut self, _ctx: &mut ModContext) -> ModResult<()> {
            Ok(())
        }

        fn subscribed_c2s_opcodes(&self) -> OpcodeMask {
            self.c2s_ops
        }

        fn subscribed_s2c_opcodes(&self) -> OpcodeMask {
            self.s2c_ops
        }

        fn on_packet(
            &mut self,
            _ctx: &mut ModContext,
            dir: PacketDirection,
            _peer_id: u32,
            opcode: u8,
            packet_bin: &mut Vec<u8>,
        ) -> ModResult<PacketVerdict> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            assert!(packet_bin.len() >= 3);
            assert_eq!(packet_bin[0], mod_packets::MOD_BIN_ABI_VERSION);
            assert_eq!(
                packet_bin[1],
                match dir {
                    PacketDirection::C2S => mod_packets::DIR_C2S,
                    PacketDirection::S2C => mod_packets::DIR_S2C,
                }
            );
            assert_eq!(packet_bin[2], opcode);
            match self.mode {
                HookBehavior::Allow => Ok(PacketVerdict::Allow),
                HookBehavior::Block => Ok(PacketVerdict::Block),
                HookBehavior::ModifyWalkX(new_x) => {
                    // C2S 0x01 Walk: [1, 0, 0x01, x_lo, x_hi, y_lo, y_hi]
                    assert_eq!(packet_bin.len(), 7);
                    packet_bin[3..5].copy_from_slice(&new_x.to_le_bytes());
                    Ok(PacketVerdict::Modify)
                }
                HookBehavior::ModifyHitLife(new_life) => {
                    // S2C 0x0C UnitHit: [1, 1, 0x0C, unit_type, unit_id(4), message, hit_class, life]
                    assert_eq!(packet_bin.len(), 11);
                    packet_bin[10] = new_life;
                    Ok(PacketVerdict::Modify)
                }
            }
        }
    }

    #[test]
    fn atomic_mask_fast_path_bypasses_unsubscribed_opcodes_and_dispatches_allow_block_modify() {
        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(hooks);
        let calls = Arc::new(AtomicUsize::new(0));

        // Subscribe only to C2S 0x01 (Walk) and S2C 0x0C (UnitHit).
        let c2s_ops = OpcodeMask::from_opcodes(&[0x01]);
        let s2c_ops = OpcodeMask::from_opcodes(&[0x0C]);
        manager
            .register_plugin(Box::new(PacketHookTestPlugin {
                id: "walk-mutator",
                c2s_ops,
                s2c_ops,
                calls: Arc::clone(&calls),
                mode: HookBehavior::ModifyWalkX(4444),
            }))
            .unwrap();
        manager.enable_mod("walk-mutator").unwrap();

        let c2s_mask = AtomicOpcodeMask::new();
        let s2c_mask = AtomicOpcodeMask::new();
        c2s_mask.store(manager.c2s_opcode_mask());
        s2c_mask.store(manager.s2c_opcode_mask());

        // 1. Unsubscribed C2S 0x03 (Run) must short-circuit with zero callback invocations.
        let run_msg = ClientMessage::Move(MoveCommand::Run(Position { x: 100, y: 200 }));
        assert_eq!(
            intercept_c2s_message_with(&mut manager, &c2s_mask, 7, &run_msg),
            InterceptedClientMessage::Allow
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // 2. Subscribed C2S 0x01 (Walk) mutates x -> 4444 via Modify verdict (exact binary buffer).
        let walk_msg = ClientMessage::Move(MoveCommand::Walk(Position { x: 1234, y: 5678 }));
        let mutated = intercept_c2s_message_with(&mut manager, &c2s_mask, 7, &walk_msg);
        match mutated {
            InterceptedClientMessage::Modify(bin) => {
                assert_eq!(
                    bin,
                    vec![
                        mod_packets::MOD_BIN_ABI_VERSION,
                        mod_packets::DIR_C2S,
                        0x01,
                        (4444u16 & 0xFF) as u8,
                        (4444u16 >> 8) as u8,
                        (5678u16 & 0xFF) as u8,
                        (5678u16 >> 8) as u8,
                    ]
                );
                let (op, wire) = mod_packets::encode_c2s_bytes_from_bin(&bin).unwrap();
                assert_eq!(op, 0x01);
                assert_eq!(
                    ClientMessage::decode(&wire).unwrap(),
                    ClientMessage::Move(MoveCommand::Walk(Position { x: 4444, y: 5678 }))
                );
            }
            other => panic!("expected Modify, got {other:?}"),
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // 3. Test Allow, Modify, and Block on S2C 0x0C (UnitHit) plus bypass on unsubscribed S2C.
        manager.disable_mod("walk-mutator").unwrap();
        let hit_frame = ServerMessage::Cast(CastPacket::UnitHit {
            unit_type: 1,
            unit_id: 99,
            message: 0x06,
            hit_class: 1,
            life: 64,
        })
        .encode();

        // Allow plugin
        manager
            .register_plugin(Box::new(PacketHookTestPlugin {
                id: "s2c-allow",
                c2s_ops: OpcodeMask::EMPTY,
                s2c_ops,
                calls: Arc::clone(&calls),
                mode: HookBehavior::Allow,
            }))
            .unwrap();
        manager.enable_mod("s2c-allow").unwrap();
        s2c_mask.store(manager.s2c_opcode_mask());
        assert_eq!(
            intercept_s2c_frame_with(&mut manager, &s2c_mask, 7, &hit_frame),
            InterceptedPacket::Allow
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Modify plugin
        manager.disable_mod("s2c-allow").unwrap();
        manager
            .register_plugin(Box::new(PacketHookTestPlugin {
                id: "s2c-modify",
                c2s_ops: OpcodeMask::EMPTY,
                s2c_ops,
                calls: Arc::clone(&calls),
                mode: HookBehavior::ModifyHitLife(19),
            }))
            .unwrap();
        manager.enable_mod("s2c-modify").unwrap();
        s2c_mask.store(manager.s2c_opcode_mask());
        match intercept_s2c_frame_with(&mut manager, &s2c_mask, 7, &hit_frame) {
            InterceptedPacket::Modify(bytes) => {
                let decoded = ServerMessage::decode(&bytes).unwrap();
                assert_eq!(
                    decoded,
                    ServerMessage::Cast(CastPacket::UnitHit {
                        unit_type: 1,
                        unit_id: 99,
                        message: 0x06,
                        hit_class: 1,
                        life: 19,
                    })
                );
            }
            other => panic!("expected Modify, got {other:?}"),
        }

        // Block plugin
        manager.disable_mod("s2c-modify").unwrap();
        manager
            .register_plugin(Box::new(PacketHookTestPlugin {
                id: "s2c-block",
                c2s_ops: OpcodeMask::EMPTY,
                s2c_ops,
                calls: Arc::clone(&calls),
                mode: HookBehavior::Block,
            }))
            .unwrap();
        manager.enable_mod("s2c-block").unwrap();
        s2c_mask.store(manager.s2c_opcode_mask());
        assert_eq!(
            intercept_s2c_frame_with(&mut manager, &s2c_mask, 7, &hit_frame),
            InterceptedPacket::Block
        );

        // Unsubscribed S2C opcode bypasses completely.
        let calls_before = calls.load(Ordering::SeqCst);
        let unsubscribed_s2c = [0x95u8, 0, 0, 0, 0];
        assert_eq!(
            intercept_s2c_frame_with(&mut manager, &s2c_mask, 7, &unsubscribed_s2c),
            InterceptedPacket::Allow
        );
        assert_eq!(calls.load(Ordering::SeqCst), calls_before);
    }

    #[test]
    fn corpse_transport_codec_roundtrips_all_sub_opcodes_and_rejects_malformed() {
        let airborne = CorpseAirborneEvent {
            unit_id: 0x1234_5678,
            impulse_kind: CorpseImpulseKind::Tornado,
            flight_ticks: 22,
        };
        let airborne_bytes = encode_corpse_airborne(airborne);
        assert_eq!(airborne_bytes.len(), 8);
        assert_eq!(airborne_bytes[0], SUB_OP_CORPSE_AIRBORNE);
        assert_eq!(
            decode_corpse_transport_s2c(&airborne_bytes).unwrap(),
            CorpseTransportS2c::Airborne(airborne)
        );

        let landed = CorpseLandedEvent {
            unit_id: 0x9988_7766,
            x: 5124,
            y: 4998,
        };
        let landed_bytes = encode_corpse_landed(landed);
        assert_eq!(landed_bytes.len(), 13);
        assert_eq!(landed_bytes[0], SUB_OP_CORPSE_LANDED);
        assert_eq!(
            decode_corpse_transport_s2c(&landed_bytes).unwrap(),
            CorpseTransportS2c::Landed(landed)
        );

        let req = RequestCorpseTransport {
            unit_id: 42,
            target_x: 5130,
            target_y: 5002,
            flight_ticks: 18,
        };
        let req_bytes = encode_request_corpse_transport(req);
        assert_eq!(req_bytes.len(), 15);
        assert_eq!(req_bytes[0], SUB_OP_REQUEST_CORPSE_TRANSPORT);
        assert_eq!(decode_request_corpse_transport(&req_bytes).unwrap(), req);

        // Malformed payloads are rejected cleanly.
        assert!(decode_corpse_transport_s2c(&[]).is_err());
        assert!(decode_corpse_transport_s2c(&[0x01, 1, 2]).is_err());
        assert!(decode_corpse_transport_s2c(&[0x01, 1, 0, 0, 0, 99, 10, 0]).is_err());
        assert!(decode_corpse_transport_s2c(&[0x02, 1, 0, 0, 0]).is_err());
        assert!(decode_corpse_transport_s2c(&[0x7F, 0, 0]).is_err());
        assert!(decode_request_corpse_transport(&[0x03, 1, 2, 3]).is_err());
        assert!(decode_request_corpse_transport(&[0x02; 15]).is_err());
    }

    fn spawn_monster_in_world(
        world: &mut ClientWorld,
        id: u32,
        class: u16,
        x: u16,
        y: u16,
        action: u8,
        life: u8,
    ) {
        let assign = MonsterAssign {
            id: ServerUnitId(id),
            class: MonsterClassId(class),
            position: Position { x, y },
            life: Life128(life),
            bits: vec![action & 0x0F],
        };
        world.monsters.apply(&MonsterPacket::Assign(assign));
    }

    #[test]
    fn corpse_airborne_suppresses_selection_and_landed_updates_coordinates_and_world_bridge() {
        let mut world = ClientWorld::new("Barbarian");
        // Living monster 10 and dead corpse 20 (mode::DEAD = 12).
        spawn_monster_in_world(&mut world, 10, 1, 5100, 5020, mode::NEUTRAL, 128);
        spawn_monster_in_world(&mut world, 20, 2, 5105, 5025, mode::DEAD, 0);
        // Corpse 30 is already no_select (e.g. redeemed / corpse_noselect) before going airborne.
        spawn_monster_in_world(&mut world, 30, 3, 5108, 5028, mode::DEAD, 0);
        let spawn30 = world.monsters.get(ServerUnitId(30)).unwrap().spawn;
        world.monsters.apply_corpse_presentation(
            ServerUnitId(30),
            spawn30,
            CorpsePresentation {
                hidden: false,
                no_select: true,
            },
        );

        let store = Arc::new(ClientCorpseTransportStore::new());
        let bridge = ClientModWorldBridge::new(Arc::clone(&store));

        assert!(
            world
                .monsters
                .get(ServerUnitId(20))
                .unwrap()
                .corpse_presentation
                .allows_selection()
        );

        // 1. S2C 0x01 CorpseAirborne marks corpse 20 airborne and suppresses hover/click.
        let airborne_payload = encode_corpse_airborne(CorpseAirborneEvent {
            unit_id: 20,
            impulse_kind: CorpseImpulseKind::Whirlwind,
            flight_ticks: 18,
        });
        store
            .handle_s2c_payload(&mut world, &airborne_payload)
            .unwrap();
        assert!(store.is_airborne(20));
        assert!(
            !world
                .monsters
                .get(ServerUnitId(20))
                .unwrap()
                .corpse_presentation
                .allows_selection(),
            "airborne corpse must suppress client hover/click selection"
        );

        // World bridge reports live monsters & corpses with airborne = true on corpse 20,
        // and encodes cleanly to the canonical 24-byte LE binary ABI record layout.
        bridge.update_from_monsters(&world.monsters);
        let snap = bridge.query_monsters_and_corpses().unwrap();
        assert_eq!(snap.len(), 3);
        let u10 = snap.iter().find(|u| u.unit_id == 10).unwrap();
        assert!(u10.alive && !u10.is_corpse && !u10.airborne && u10.hp == 128);
        let u20 = snap.iter().find(|u| u.unit_id == 20).unwrap();
        assert!(!u20.alive && u20.is_corpse && u20.airborne && u20.x == 5105 && u20.y == 5025);
        let bin_units = d2_mod::binary::encode_world_units(&snap).unwrap();
        assert_eq!(
            bin_units.len(),
            3 + snap.len() * d2_mod::binary::WORLD_UNIT_RECORD_LEN
        );
        assert_eq!(bin_units[0], d2_mod::binary::MOD_BIN_ABI_VERSION);
        assert_eq!(u16::from_le_bytes([bin_units[1], bin_units[2]]), 3);
        // Second record (unit 20) carries CORPSE | AIRBORNE flag bits at offset 3 + 24 + 7.
        let u20_flags = bin_units[3 + d2_mod::binary::WORLD_UNIT_RECORD_LEN + 7];
        assert_eq!(
            u20_flags,
            d2_mod::binary::WORLD_UNIT_FLAG_CORPSE | d2_mod::binary::WORLD_UNIT_FLAG_AIRBORNE
        );
        assert_eq!(d2_mod::binary::decode_world_units(&bin_units).unwrap(), snap);

        // 2. S2C 0x02 CorpseLanded updates local coordinates, clears airborne, restores selection.
        let landed_payload = encode_corpse_landed(CorpseLandedEvent {
            unit_id: 20,
            x: 5112,
            y: 5031,
        });
        store
            .handle_s2c_payload(&mut world, &landed_payload)
            .unwrap();
        assert!(!store.is_airborne(20));
        let corpse20 = world.monsters.get(ServerUnitId(20)).unwrap();
        assert_eq!(corpse20.position, Position { x: 5112, y: 5031 });
        assert!(
            corpse20.corpse_presentation.allows_selection(),
            "landed corpse must restore hover/click selection"
        );

        bridge.update_from_monsters(&world.monsters);
        let snap_after = bridge.query_monsters_and_corpses().unwrap();
        let u20_after = snap_after.iter().find(|u| u.unit_id == 20).unwrap();
        assert!(!u20_after.airborne && u20_after.x == 5112 && u20_after.y == 5031);

        // Events were buffered in arrival order for RagdollWorld convergence.
        let events = store.drain_events();
        assert_eq!(
            events,
            vec![
                CorpseTransportS2c::Airborne(CorpseAirborneEvent {
                    unit_id: 20,
                    impulse_kind: CorpseImpulseKind::Whirlwind,
                    flight_ticks: 18,
                }),
                CorpseTransportS2c::Landed(CorpseLandedEvent {
                    unit_id: 20,
                    x: 5112,
                    y: 5031,
                }),
            ]
        );
        assert!(store.drain_events().is_empty());

        // 3. Pre-existing no_select on corpse 30 is preserved across airborne -> landed.
        store
            .handle_s2c_payload(
                &mut world,
                &encode_corpse_airborne(CorpseAirborneEvent {
                    unit_id: 30,
                    impulse_kind: CorpseImpulseKind::Blast,
                    flight_ticks: 12,
                }),
            )
            .unwrap();
        store
            .handle_s2c_payload(
                &mut world,
                &encode_corpse_landed(CorpseLandedEvent {
                    unit_id: 30,
                    x: 5115,
                    y: 5033,
                }),
            )
            .unwrap();
        let corpse30 = world.monsters.get(ServerUnitId(30)).unwrap();
        assert_eq!(corpse30.position, Position { x: 5115, y: 5033 });
        assert!(
            !corpse30.corpse_presentation.allows_selection(),
            "pre-existing no_select must not be cleared on landing"
        );

        // 4. Outbound 0x03 RequestCorpseTransport routes via ModNetSender on ragdoll-physics channel
        //    and clamps flight_ticks to MAX_CLIENT_FLIGHT_TICKS.
        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(hooks);
        let mut channels = d2_mod::ModChannelMap::new();
        channels.insert_exact(9, RAGDOLL_MOD_ID).unwrap();
        let (_guard, sender) = ModNetSessionGuard::activate_isolated(&mut manager, channels);

        request_corpse_transport_on(
            sender.as_ref(),
            RequestCorpseTransport {
                unit_id: 20,
                target_x: 5120,
                target_y: 5035,
                flight_ticks: 200,
            },
        )
        .unwrap();
        let outbound = sender.drain_outbound();
        assert_eq!(outbound.len(), 1);
        assert_eq!(outbound[0].channel_id, 9);
        let decoded_req = decode_request_corpse_transport(&outbound[0].payload).unwrap();
        assert_eq!(decoded_req.unit_id, 20);
        assert_eq!(decoded_req.target_x, 5120);
        assert_eq!(decoded_req.target_y, 5035);
        assert_eq!(decoded_req.flight_ticks, MAX_CLIENT_FLIGHT_TICKS);

        // Read-only client bridge refuses authoritative server mutations cleanly.
        assert!(bridge.set_corpse_airborne(20, true).is_err());
        assert!(bridge.land_corpse(20, 5120, 5035).is_err());
        let _ = ClientModNetSender::new();
    }

    #[test]
    fn difficulty_scaling_routes_native_e8_when_negotiated_and_chat_on_legacy() {
        let native_with_cap = Profile::new(95032, REQUIRED_CAPABILITIES | CAP_DIFFICULTY_SCALING);
        let native_without_cap = Profile::new(95032, REQUIRED_CAPABILITIES);

        // 1. Legacy 1.14d (profile = None) and profile without CAP_DIFFICULTY_SCALING use chat.
        assert_eq!(
            route_difficulty_scaling(None, PlayersScaling::Custom(8).custom_count()),
            DifficultyScalingRoute::LegacyChat
        );
        assert_eq!(
            route_difficulty_scaling(
                Some(native_without_cap),
                PlayersScaling::Custom(5).custom_count()
            ),
            DifficultyScalingRoute::LegacyChat
        );

        let world = ClientWorld::new("Sorceress");
        let mut wire = Wire::default();
        let chat_cmd = PlayersScaling::Custom(5).wire_chat_command();
        let chat_msg = wire.command(&chat_cmd, &world).unwrap();
        assert_eq!(chat_msg.opcode(), 0x15);

        // 2. Native D2R with CAP_DIFFICULTY_SCALING routes directly to Session::send_difficulty_scaling (0xE8).
        assert_eq!(
            route_difficulty_scaling(
                Some(native_with_cap),
                PlayersScaling::Custom(8).custom_count()
            ),
            DifficultyScalingRoute::NativePacket(Some(8))
        );
        assert_eq!(
            route_difficulty_scaling(Some(native_with_cap), PlayersScaling::Auto.custom_count()),
            DifficultyScalingRoute::NativePacket(None)
        );

        // Loopback Session check verifying exact C2S 0xE8 wire bytes written by Session::send_difficulty_scaling.
        let profile = Profile::new(95032, ALL_CAPABILITIES);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            use std::io::Write;
            let (mut sock, _) = listener.accept().unwrap();
            negotiate_server(&mut sock, profile).unwrap();
            // Send 0xAF compression greeting (uncompressed mode 0).
            sock.write_all(&[0xAF, 0x00]).unwrap();
            // Read client logon (0x68, 37 bytes).
            let mut logon_buf = [0u8; 37];
            sock.read_exact(&mut logon_buf).unwrap();
            // Reply with 0x01 GameFlags (8 bytes) + 0x00 Ready.
            sock.write_all(&[0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00])
                .unwrap();
            sock.flush().unwrap();
            // Read client 0x6B EnterGame, then send 0x02 LoadSuccess.
            let mut enter = [0u8; 1];
            sock.read_exact(&mut enter).unwrap();
            assert_eq!(enter[0], 0x6B);
            sock.write_all(&[0x02]).unwrap();
            sock.flush().unwrap();
            // Read the two 3-byte 0xE8 frames sent by the client.
            let mut frames = [0u8; 6];
            sock.read_exact(&mut frames).unwrap();
            frames
        });

        let logon = d2_gs::d2gs::GameLogon {
            game_hash: 1,
            game_token: 2,
            character_class: 1,
            locale: 0,
            character_name: "Sorceress",
        };
        let mut session =
            Session::connect_realm_d2r(addr, &logon, Duration::from_secs(3), profile).unwrap();
        match route_difficulty_scaling(session.d2r_profile(), PlayersScaling::Custom(8).custom_count()) {
            DifficultyScalingRoute::NativePacket(custom) => {
                session.send_difficulty_scaling(custom).unwrap();
            }
            DifficultyScalingRoute::LegacyChat => panic!("expected native 0xE8 route"),
        }
        match route_difficulty_scaling(session.d2r_profile(), PlayersScaling::Auto.custom_count()) {
            DifficultyScalingRoute::NativePacket(custom) => {
                session.send_difficulty_scaling(custom).unwrap();
            }
            DifficultyScalingRoute::LegacyChat => panic!("expected native 0xE8 route"),
        }
        let received = server.join().unwrap();
        assert_eq!(decode_difficulty_scaling_request(&received[0..3]).unwrap(), Some(8));
        assert_eq!(decode_difficulty_scaling_request(&received[3..6]).unwrap(), None);
    }

    struct SyntheticAssignTables;

    impl AssignTables for SyntheticAssignTables {
        fn comp_info(&self, _class: MonsterClassId, _component: usize) -> Option<u32> {
            Some(4)
        }

        fn stat_send_bits(&self, stat: u16) -> Option<(u8, u8)> {
            match stat {
                67 => Some((0, 7)),
                _ => None,
            }
        }
    }

    fn synthetic_packet_tables() -> ClientModPacketTables {
        let isc = Table::parse(
            "itemstatcost.txt",
            concat!(
                "Stat\tID\tSave Bits\tSave Add\tSave Param Bits\tCSvBits\tCSvParam\tValShift\tSend Bits\tSend Param Bits\tSigned\n",
                "strength\t0\t8\t32\t0\t10\t0\t0\t11\t0\t0\n",
                "item_maxdamage_percent\t17\t9\t0\t0\t0\t0\t0\t0\t0\t0\n",
                "item_mindamage_percent\t18\t9\t0\t0\t0\t0\t0\t0\t0\t0\n",
                "armorclass\t31\t11\t10\t0\t0\t0\t0\t0\t0\t0\n",
                "fireresist\t39\t8\t50\t0\t0\t0\t0\t8\t0\t1\n",
                "velocitypercent\t67\t7\t30\t0\t0\t0\t0\t7\t0\t1\n",
                "durability\t72\t8\t0\t0\t0\t0\t0\t0\t0\t0\n",
                "maxdurability\t73\t8\t0\t0\t0\t0\t0\t0\t0\t0\n",
                "item_numsockets\t194\t4\t0\t0\t0\t0\t0\t0\t0\t0\n",
            )
            .as_bytes(),
        );
        let types = Table::parse(
            "itemtypes.txt",
            b"ItemType\tCode\tEquiv1\tEquiv2\nArmor\tarmo\t\t\nHelm\thelm\tarmo\t\nMisc\tmisc\t\t\n",
        );
        let weapons = Table::parse("weapons.txt", b"name\tcode\ttype\ttype2\tstackable\n");
        let armor = Table::parse("armor.txt", b"name\tcode\ttype\ttype2\nCap\tcap\thelm\t\n");
        let misc = Table::parse(
            "misc.txt",
            b"name\tcode\ttype\ttype2\tstackable\tquest\tquestdiffcheck\tAdvancedStashStackable\n",
        );
        let save = TxtSaveTables::from_tables(&isc, &types, [&weapons, &armor, &misc]);
        let state_widths = BTreeMap::from([
            (
                39u16,
                SendWidth {
                    bits: 8,
                    param_bits: 0,
                    signed: true,
                },
            ),
            (
                67u16,
                SendWidth {
                    bits: 7,
                    param_bits: 0,
                    signed: true,
                },
            ),
        ]);
        ClientModPacketTables::new(
            Some(Box::new(save)),
            Some(Box::new(SyntheticAssignTables)),
            state_widths,
        )
    }

    struct BitstreamMutatorPlugin {
        s2c_ops: OpcodeMask,
        calls: Arc<AtomicUsize>,
        saw_decoded: Arc<Mutex<Vec<(u8, bool)>>>,
        mutate: bool,
    }

    impl ModPlugin for BitstreamMutatorPlugin {
        fn metadata(&self) -> PluginMetadata {
            PluginMetadata::new("bitstream-mutator", "bitstream-mutator", "1.0.0")
        }

        fn on_enable(&mut self, _ctx: &mut ModContext) -> ModResult<()> {
            Ok(())
        }

        fn subscribed_s2c_opcodes(&self) -> OpcodeMask {
            self.s2c_ops
        }

        fn on_packet(
            &mut self,
            _ctx: &mut ModContext,
            dir: PacketDirection,
            _peer_id: u32,
            opcode: u8,
            packet_bin: &mut Vec<u8>,
        ) -> ModResult<PacketVerdict> {
            use d2_gs::d2gs_messages::s2c;
            use d2_gs::mod_packets::binary::{
                self as pkt_bin, BinReader, BinWriter, DIR_S2C, MOD_BIN_ABI_VERSION,
            };
            use d2_gs::mod_packets::{DecodedItemPosition, DecodedUnitState};

            self.calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(dir, PacketDirection::S2C);
            assert!(packet_bin.len() >= 3);
            assert_eq!(packet_bin[0], MOD_BIN_ABI_VERSION);
            assert_eq!(packet_bin[1], DIR_S2C);
            assert_eq!(packet_bin[2], opcode);

            let mut r = BinReader::new(&packet_bin[3..]);
            match opcode {
                0x9C => {
                    let pkt: s2c::ItemWorld = pkt_bin::deserialize_from_reader(&mut r).unwrap();
                    let mut decoded = r.read_opt(pkt_bin::read_decoded_item).unwrap();
                    r.finish().unwrap();
                    let has_decoded = decoded.is_some();
                    self.saw_decoded.lock().unwrap().push((opcode, has_decoded));
                    if !self.mutate || !has_decoded {
                        return Ok(PacketVerdict::Allow);
                    }
                    let item = decoded.as_mut().unwrap();
                    assert_eq!(item.code.as_deref(), Some("cap"));
                    item.defense = Some(99);
                    item.ilvl = Some(95);
                    item.stats[0].value = 42;
                    let mut out = vec![MOD_BIN_ABI_VERSION, DIR_S2C, opcode];
                    pkt_bin::serialize_into(&pkt, &mut out).unwrap();
                    let mut w = BinWriter::new();
                    w.write_opt(&decoded, pkt_bin::write_decoded_item).unwrap();
                    out.extend_from_slice(w.as_slice());
                    *packet_bin = out;
                    Ok(PacketVerdict::Modify)
                }
                0x9D => {
                    let pkt: s2c::ItemOwned = pkt_bin::deserialize_from_reader(&mut r).unwrap();
                    let mut decoded = r.read_opt(pkt_bin::read_decoded_item).unwrap();
                    r.finish().unwrap();
                    let has_decoded = decoded.is_some();
                    self.saw_decoded.lock().unwrap().push((opcode, has_decoded));
                    if !self.mutate || !has_decoded {
                        return Ok(PacketVerdict::Allow);
                    }
                    let item = decoded.as_mut().unwrap();
                    assert_eq!(item.code.as_deref(), Some("cap"));
                    assert!(matches!(item.position, DecodedItemPosition::Stored { .. }));
                    item.defense = Some(77);
                    item.stats[0].value = 28;
                    let mut out = vec![MOD_BIN_ABI_VERSION, DIR_S2C, opcode];
                    pkt_bin::serialize_into(&pkt, &mut out).unwrap();
                    let mut w = BinWriter::new();
                    w.write_opt(&decoded, pkt_bin::write_decoded_item).unwrap();
                    out.extend_from_slice(w.as_slice());
                    *packet_bin = out;
                    Ok(PacketVerdict::Modify)
                }
                0xAC => {
                    let pkt: s2c::AssignNpc = pkt_bin::deserialize_from_reader(&mut r).unwrap();
                    let mut decoded = r.read_opt(pkt_bin::read_decoded_assign).unwrap();
                    r.finish().unwrap();
                    let has_decoded = decoded.is_some();
                    self.saw_decoded.lock().unwrap().push((opcode, has_decoded));
                    if !self.mutate || !has_decoded {
                        return Ok(PacketVerdict::Allow);
                    }
                    let assign = decoded.as_mut().unwrap();
                    assign.unique.as_mut().unwrap().umods = vec![5, 17, 28];
                    assign.stats[0].value = 40;
                    let mut out = vec![MOD_BIN_ABI_VERSION, DIR_S2C, opcode];
                    pkt_bin::serialize_into(&pkt, &mut out).unwrap();
                    let mut w = BinWriter::new();
                    w.write_opt(&decoded, pkt_bin::write_decoded_assign).unwrap();
                    out.extend_from_slice(w.as_slice());
                    *packet_bin = out;
                    Ok(PacketVerdict::Modify)
                }
                0xA8 => {
                    let pkt: s2c::SetState = pkt_bin::deserialize_from_reader(&mut r).unwrap();
                    let mut decoded = r.read_opt(pkt_bin::read_decoded_state_stats).unwrap();
                    r.finish().unwrap();
                    let has_decoded = decoded.is_some();
                    self.saw_decoded.lock().unwrap().push((opcode, has_decoded));
                    if !self.mutate || !has_decoded {
                        return Ok(PacketVerdict::Allow);
                    }
                    decoded.as_mut().unwrap()[0].value = 35;
                    let mut out = vec![MOD_BIN_ABI_VERSION, DIR_S2C, opcode];
                    pkt_bin::serialize_into(&pkt, &mut out).unwrap();
                    let mut w = BinWriter::new();
                    w.write_opt(&decoded, |w, l| pkt_bin::write_decoded_state_stats(w, l))
                        .unwrap();
                    out.extend_from_slice(w.as_slice());
                    *packet_bin = out;
                    Ok(PacketVerdict::Modify)
                }
                0xAA => {
                    let pkt: s2c::AddState = pkt_bin::deserialize_from_reader(&mut r).unwrap();
                    let mut decoded = r.read_opt(pkt_bin::read_decoded_unit_states).unwrap();
                    r.finish().unwrap();
                    let has_decoded = decoded.is_some();
                    self.saw_decoded.lock().unwrap().push((opcode, has_decoded));
                    if !self.mutate || !has_decoded {
                        return Ok(PacketVerdict::Allow);
                    }
                    let states = decoded.as_mut().unwrap();
                    states[0].stats.as_mut().unwrap()[0].value = 21;
                    states.push(DecodedUnitState {
                        state: 42,
                        stats: None,
                    });
                    let mut out = vec![MOD_BIN_ABI_VERSION, DIR_S2C, opcode];
                    pkt_bin::serialize_into(&pkt, &mut out).unwrap();
                    let mut w = BinWriter::new();
                    w.write_opt(&decoded, |w, l| pkt_bin::write_decoded_unit_states(w, l))
                        .unwrap();
                    out.extend_from_slice(w.as_slice());
                    *packet_bin = out;
                    Ok(PacketVerdict::Modify)
                }
                _ => {
                    self.saw_decoded.lock().unwrap().push((opcode, false));
                    Ok(PacketVerdict::Allow)
                }
            }
        }
    }

    fn build_sample_bitstream_frames(
        tables: &dyn ModPacketTables,
        class_id: u16,
    ) -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
        use d2_gs::d2gs_messages::s2c;
        use d2_gs::mod_packets::{
            DecodedItem, DecodedItemPosition, DecodedItemStat, DecodedQualityData,
            encode_item_bits,
        };
        use d2_gs::monsters::{AssignBits, AssignStop, SentStat, UniqueInfo, encode_assign_bits};
        use d2_gs::unit_states::{StateMessage, StateStat};

        const FLAG_IDENTIFIED: u32 = 0x10;
        const FLAG_SOCKETED: u32 = 0x800;

        let item_tables = tables.item_tables().unwrap();
        let assign_tables = tables.assign_tables().unwrap();

        let world_item = DecodedItem {
            id: 4242,
            action: 0x00,
            code: Some("cap".into()),
            flags: FLAG_IDENTIFIED | FLAG_SOCKETED,
            format: 101,
            mode: 3,
            position: DecodedItemPosition::Ground { x: 5100, y: 5200 },
            n_socketed: Some(0),
            ilvl: Some(85),
            quality: Some(4),
            gfx: None,
            auto_affix: None,
            quality_data: Some(DecodedQualityData::Magic {
                prefix: Some(123),
                suffix: Some(456),
            }),
            runeword: None,
            ear: None,
            personal_name: None,
            defense: Some(12),
            durability: Some(9),
            max_durability: Some(12),
            quantity: None,
            gold: None,
            quest_difficulty: None,
            sockets: Some(2),
            set_mask: None,
            stats: vec![
                DecodedItemStat {
                    id: 0,
                    param: 0,
                    value: 15,
                },
                DecodedItemStat {
                    id: 17,
                    param: 0,
                    value: 50,
                },
                DecodedItemStat {
                    id: 18,
                    param: 0,
                    value: 50,
                },
            ],
            set_stats: Vec::new(),
            runeword_stats: Vec::new(),
        };
        let raw_9c = ServerMessage::ItemWorld(s2c::ItemWorld {
            action: 0x00,
            component: 1,
            item_id: 4242,
            bits: encode_item_bits(&world_item, item_tables).unwrap(),
        })
        .encode();

        let owned_item = DecodedItem {
            id: 5353,
            action: 0x04,
            code: Some("cap".into()),
            flags: FLAG_IDENTIFIED,
            format: 101,
            mode: 0,
            position: DecodedItemPosition::Stored {
                body_loc: 0,
                x: 2,
                y: 1,
                page: 1,
            },
            n_socketed: Some(0),
            ilvl: Some(70),
            quality: Some(4),
            gfx: None,
            auto_affix: None,
            quality_data: Some(DecodedQualityData::Magic {
                prefix: Some(10),
                suffix: Some(20),
            }),
            runeword: None,
            ear: None,
            personal_name: None,
            defense: Some(14),
            durability: Some(12),
            max_durability: Some(12),
            quantity: None,
            gold: None,
            quest_difficulty: None,
            sockets: None,
            set_mask: None,
            stats: vec![DecodedItemStat {
                id: 0,
                param: 0,
                value: 11,
            }],
            set_stats: Vec::new(),
            runeword_stats: Vec::new(),
        };
        let raw_9d = ServerMessage::ItemOwned(s2c::ItemOwned {
            action: 0x04,
            component: 1,
            item_id: 5353,
            owner_type: 0,
            owner_id: 77,
            bits: encode_item_bits(&owned_item, item_tables).unwrap(),
        })
        .encode();

        let assign_bits = AssignBits {
            mode: 1,
            components: Some([0; 16]),
            unique: Some(UniqueInfo {
                champion: false,
                unique: true,
                superunique: false,
                minion: false,
                ghostly: false,
                superunique_id: None,
                umods: vec![5, 17],
                name_seed: 0x1234,
                hireling_owner: None,
            }),
            stored_owner: None,
            stats: vec![SentStat {
                stat: 67,
                param: 0,
                value: 25,
            }],
            padding_bits: 0,
            stop: AssignStop::Complete,
        };
        let raw_ac = ServerMessage::AssignNpc(s2c::AssignNpc {
            unit_id: 700,
            class_id,
            x: 5000,
            y: 5000,
            life: 128,
            bits: encode_assign_bits(MonsterClassId(class_id), &assign_bits, Some(assign_tables))
                .unwrap(),
        })
        .encode();

        let raw_a8 = StateMessage::Set {
            unit_type: 0,
            unit_id: 77,
            state: 12,
            stats: vec![
                StateStat {
                    stat: 39,
                    param: 0,
                    value: -25,
                },
                StateStat {
                    stat: 67,
                    param: 0,
                    value: 15,
                },
            ],
        }
        .to_server_message(|id| tables.state_stat_width(id))
        .unwrap()
        .encode();

        let raw_aa = StateMessage::All {
            unit_type: 0,
            unit_id: 77,
            states: vec![
                (
                    12,
                    Some(vec![StateStat {
                        stat: 39,
                        param: 0,
                        value: 10,
                    }]),
                ),
                (31, None),
            ],
        }
        .to_server_message(|id| tables.state_stat_width(id))
        .unwrap()
        .encode();

        (raw_9c, raw_9d, raw_ac, raw_a8, raw_aa)
    }

    #[test]
    fn client_mod_packet_tables_roundtrip_items_npc_and_states_via_packet_hooks() {
        let tables = synthetic_packet_tables();
        let (raw_9c, raw_9d, raw_ac, raw_a8, raw_aa) = build_sample_bitstream_frames(&tables, 1);

        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(hooks);
        let calls = Arc::new(AtomicUsize::new(0));
        let saw_decoded = Arc::new(Mutex::new(Vec::new()));

        let s2c_ops = OpcodeMask::from_opcodes(&[0x9C, 0x9D, 0xAC, 0xA8, 0xAA]);
        manager
            .register_plugin(Box::new(BitstreamMutatorPlugin {
                s2c_ops,
                calls: Arc::clone(&calls),
                saw_decoded: Arc::clone(&saw_decoded),
                mutate: true,
            }))
            .unwrap();
        manager.enable_mod("bitstream-mutator").unwrap();

        let mask = AtomicOpcodeMask::new();
        mask.store(manager.s2c_opcode_mask());

        use d2_gs::d2gs_messages::s2c;
        use d2_gs::mod_packets::binary::{self as pkt_bin, BinReader};

        // 1. 0x9C ItemWorld: decoded -> mutated -> re-encoded wire bytes round-trip.
        let mod_9c = match intercept_s2c_frame_with_tables(&mut manager, &mask, 7, &raw_9c, Some(&tables)) {
            InterceptedPacket::Modify(bytes) => bytes,
            other => panic!("expected Modify for 0x9C, got {other:?}"),
        };
        let (op_9c, rt_9c_bin) =
            mod_packets::decode_s2c_frame_to_bin_with_tables(&mod_9c, Some(&tables)).unwrap();
        assert_eq!(op_9c, 0x9C);
        let mut r_9c = BinReader::new(&rt_9c_bin[3..]);
        let _pkt_9c: s2c::ItemWorld = pkt_bin::deserialize_from_reader(&mut r_9c).unwrap();
        let rt_9c = r_9c.read_opt(pkt_bin::read_decoded_item).unwrap().unwrap();
        r_9c.finish().unwrap();
        assert_eq!(rt_9c.defense, Some(99));
        assert_eq!(rt_9c.ilvl, Some(95));
        assert_eq!(rt_9c.stats[0].value, 42);
        assert_eq!(rt_9c.stats[1].value, 50);
        assert_eq!(rt_9c.stats[2].value, 50);

        // 2. 0x9D ItemOwned: decoded -> mutated -> re-encoded wire bytes preserve owner header.
        let mod_9d = match intercept_s2c_frame_with_tables(&mut manager, &mask, 7, &raw_9d, Some(&tables)) {
            InterceptedPacket::Modify(bytes) => bytes,
            other => panic!("expected Modify for 0x9D, got {other:?}"),
        };
        let (op_9d, rt_9d_bin) =
            mod_packets::decode_s2c_frame_to_bin_with_tables(&mod_9d, Some(&tables)).unwrap();
        assert_eq!(op_9d, 0x9D);
        let mut r_9d = BinReader::new(&rt_9d_bin[3..]);
        let pkt_9d: s2c::ItemOwned = pkt_bin::deserialize_from_reader(&mut r_9d).unwrap();
        let rt_9d = r_9d.read_opt(pkt_bin::read_decoded_item).unwrap().unwrap();
        r_9d.finish().unwrap();
        assert_eq!(pkt_9d.owner_type, 0);
        assert_eq!(pkt_9d.owner_id, 77);
        assert_eq!(rt_9d.defense, Some(77));
        assert_eq!(rt_9d.stats[0].value, 28);

        // 3. 0xAC AssignNpc: decoded -> mutated umods & stat -> re-encoded wire bytes round-trip.
        let mod_ac = match intercept_s2c_frame_with_tables(&mut manager, &mask, 7, &raw_ac, Some(&tables)) {
            InterceptedPacket::Modify(bytes) => bytes,
            other => panic!("expected Modify for 0xAC, got {other:?}"),
        };
        let (op_ac, rt_ac_bin) =
            mod_packets::decode_s2c_frame_to_bin_with_tables(&mod_ac, Some(&tables)).unwrap();
        assert_eq!(op_ac, 0xAC);
        let mut r_ac = BinReader::new(&rt_ac_bin[3..]);
        let _pkt_ac: s2c::AssignNpc = pkt_bin::deserialize_from_reader(&mut r_ac).unwrap();
        let rt_ac = r_ac.read_opt(pkt_bin::read_decoded_assign).unwrap().unwrap();
        r_ac.finish().unwrap();
        assert_eq!(rt_ac.unique.as_ref().unwrap().umods, vec![5, 17, 28]);
        assert_eq!(rt_ac.stats[0].value, 40);

        // 4. 0xA8 SetState: decoded_stats -> mutated fire resist -> re-encoded wire bytes round-trip.
        let mod_a8 = match intercept_s2c_frame_with_tables(&mut manager, &mask, 7, &raw_a8, Some(&tables)) {
            InterceptedPacket::Modify(bytes) => bytes,
            other => panic!("expected Modify for 0xA8, got {other:?}"),
        };
        let (op_a8, rt_a8_bin) =
            mod_packets::decode_s2c_frame_to_bin_with_tables(&mod_a8, Some(&tables)).unwrap();
        assert_eq!(op_a8, 0xA8);
        let mut r_a8 = BinReader::new(&rt_a8_bin[3..]);
        let _pkt_a8: s2c::SetState = pkt_bin::deserialize_from_reader(&mut r_a8).unwrap();
        let rt_a8 = r_a8
            .read_opt(pkt_bin::read_decoded_state_stats)
            .unwrap()
            .unwrap();
        r_a8.finish().unwrap();
        assert_eq!(rt_a8[0].stat, 39);
        assert_eq!(rt_a8[0].value, 35);
        assert_eq!(rt_a8[1].value, 15);

        // 5. 0xAA AddState: decoded_states -> mutated stat + appended state -> round-trip.
        let mod_aa = match intercept_s2c_frame_with_tables(&mut manager, &mask, 7, &raw_aa, Some(&tables)) {
            InterceptedPacket::Modify(bytes) => bytes,
            other => panic!("expected Modify for 0xAA, got {other:?}"),
        };
        let (op_aa, rt_aa_bin) =
            mod_packets::decode_s2c_frame_to_bin_with_tables(&mod_aa, Some(&tables)).unwrap();
        assert_eq!(op_aa, 0xAA);
        let mut r_aa = BinReader::new(&rt_aa_bin[3..]);
        let _pkt_aa: s2c::AddState = pkt_bin::deserialize_from_reader(&mut r_aa).unwrap();
        let rt_aa = r_aa
            .read_opt(pkt_bin::read_decoded_unit_states)
            .unwrap()
            .unwrap();
        r_aa.finish().unwrap();
        assert_eq!(rt_aa[0].stats.as_ref().unwrap()[0].value, 21);
        assert_eq!(rt_aa[1].state, 31);
        assert_eq!(rt_aa[2].state, 42);
        assert_eq!(calls.load(Ordering::SeqCst), 5);
        assert_eq!(
            *saw_decoded.lock().unwrap(),
            vec![
                (0x9C, true),
                (0x9D, true),
                (0xAC, true),
                (0xA8, true),
                (0xAA, true),
            ]
        );

        // 6. Fallback when tables are absent (`None`): raw/header decode succeeds without `decoded*`.
        saw_decoded.lock().unwrap().clear();
        for frame in [&raw_9c, &raw_9d, &raw_ac, &raw_a8, &raw_aa] {
            assert_eq!(
                intercept_s2c_frame_with(&mut manager, &mask, 7, frame),
                InterceptedPacket::Allow
            );
        }
        assert_eq!(
            *saw_decoded.lock().unwrap(),
            vec![
                (0x9C, false),
                (0x9D, false),
                (0xAC, false),
                (0xA8, false),
                (0xAA, false),
            ]
        );

        // 7. Zero-overhead mask bypass: empty mask skips all 5 bitstream opcodes with 0 calls.
        let empty_mask = AtomicOpcodeMask::new();
        let calls_before = calls.load(Ordering::SeqCst);
        for frame in [&raw_9c, &raw_9d, &raw_ac, &raw_a8, &raw_aa] {
            assert_eq!(
                intercept_s2c_frame_with_tables(&mut manager, &empty_mask, 7, frame, Some(&tables)),
                InterceptedPacket::Allow
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), calls_before);
    }

    #[test]
    fn client_mod_packet_tables_from_d2r_files_decodes_items_and_states() {
        let files = crate::server_stats::tests::native_files();
        let tables = ClientModPacketTables::from_d2r_files(&files, None).unwrap();
        assert!(tables.has_any_tables());
        assert!(tables.item_tables().unwrap().base(*b"cap ").unwrap().armor);
        let fire_res = tables.item_tables().unwrap().stat(39).unwrap();
        assert_eq!((fire_res.save_bits, fire_res.save_add), (9, 200));
        assert_eq!(
            tables.state_stat_width(39),
            Some(SendWidth {
                bits: 9,
                param_bits: 0,
                signed: true,
            })
        );

        // Round-trip a 0xA8 SetState carrying a D2R 9-bit signed resistance stat (-120) via canonical binary ABI.
        use d2_gs::d2gs_messages::s2c;
        use d2_gs::mod_packets::binary::{self as pkt_bin, BinReader, BinWriter, DIR_S2C, MOD_BIN_ABI_VERSION};
        use d2_gs::unit_states::{StateMessage, StateStat};
        let raw_a8 = StateMessage::Set {
            unit_type: 0,
            unit_id: 1,
            state: 12,
            stats: vec![StateStat {
                stat: 39,
                param: 0,
                value: -120,
            }],
        }
        .to_server_message(|id| tables.state_stat_width(id))
        .unwrap()
        .encode();
        let (op, bin) =
            mod_packets::decode_s2c_frame_to_bin_with_tables(&raw_a8, Some(&tables)).unwrap();
        assert_eq!(op, 0xA8);
        let mut r = BinReader::new(&bin[3..]);
        let pkt: s2c::SetState = pkt_bin::deserialize_from_reader(&mut r).unwrap();
        let mut stats = r
            .read_opt(pkt_bin::read_decoded_state_stats)
            .unwrap()
            .unwrap();
        r.finish().unwrap();
        assert_eq!(stats[0].value, -120);
        stats[0].value = 75;
        let mut mut_bin = vec![MOD_BIN_ABI_VERSION, DIR_S2C, 0xA8];
        pkt_bin::serialize_into(&pkt, &mut mut_bin).unwrap();
        let mut w = BinWriter::new();
        w.write_opt(&Some(stats), |w, l| pkt_bin::write_decoded_state_stats(w, l))
            .unwrap();
        mut_bin.extend_from_slice(w.as_slice());
        let (_, mutated) =
            mod_packets::encode_s2c_bytes_from_bin_with_tables(&mut_bin, Some(&tables)).unwrap();
        let (_, rt_bin) =
            mod_packets::decode_s2c_frame_to_bin_with_tables(&mutated, Some(&tables)).unwrap();
        let mut r2 = BinReader::new(&rt_bin[3..]);
        let _: s2c::SetState = pkt_bin::deserialize_from_reader(&mut r2).unwrap();
        let rt_stats = r2
            .read_opt(pkt_bin::read_decoded_state_stats)
            .unwrap()
            .unwrap();
        r2.finish().unwrap();
        assert_eq!(rt_stats[0].value, 75);
    }

    #[test]
    #[ignore = "requires installed D2R game files via D2R_GAME_FILES"]
    fn client_mod_packet_tables_installed_d2r_roundtrips_all_five_opcodes() {
        let files = d2r_assets::gamefiles::require();
        let monster_catalog = Arc::new(MonsterCatalog::load(
            files,
            d2r_assets::monster_catalog::DEFAULT_LANGUAGE,
        ));
        let tables = ClientModPacketTables::from_d2r_files(files, Some(monster_catalog)).unwrap();
        // Monster class 0 = skeleton1 in installed D2R monstats.txt / monstats2.txt.
        let (raw_9c, raw_9d, raw_ac, raw_a8, raw_aa) = build_sample_bitstream_frames(&tables, 0);

        let hooks = Arc::new(HookRegistry::new());
        let mut manager = ModManager::new(hooks);
        let calls = Arc::new(AtomicUsize::new(0));
        let saw_decoded = Arc::new(Mutex::new(Vec::new()));
        let s2c_ops = OpcodeMask::from_opcodes(&[0x9C, 0x9D, 0xAC, 0xA8, 0xAA]);
        manager
            .register_plugin(Box::new(BitstreamMutatorPlugin {
                s2c_ops,
                calls: Arc::clone(&calls),
                saw_decoded: Arc::clone(&saw_decoded),
                mutate: true,
            }))
            .unwrap();
        manager.enable_mod("bitstream-mutator").unwrap();
        let mask = AtomicOpcodeMask::new();
        mask.store(manager.s2c_opcode_mask());

        for (expected_op, frame) in [
            (0x9C, &raw_9c),
            (0x9D, &raw_9d),
            (0xAC, &raw_ac),
            (0xA8, &raw_a8),
            (0xAA, &raw_aa),
        ] {
            let InterceptedPacket::Modify(mutated) =
                intercept_s2c_frame_with_tables(&mut manager, &mask, 1, frame, Some(&tables))
            else {
                panic!("expected Modify on installed D2R tables for 0x{expected_op:02X}");
            };
            let (rt_op, rt_bin) =
                mod_packets::decode_s2c_frame_to_bin_with_tables(&mutated, Some(&tables)).unwrap();
            assert_eq!(rt_op, expected_op);
            assert_eq!(rt_bin[0], mod_packets::MOD_BIN_ABI_VERSION);
            assert_eq!(rt_bin[1], mod_packets::DIR_S2C);
            assert_eq!(rt_bin[2], expected_op);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 5);
    }
}
