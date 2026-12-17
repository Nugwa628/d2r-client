# Value Tables & Protocol Enums

All constants and enumerations on this page are extracted directly from the live `d2-proto`
and `d2r-client` Rust sources and wire specifications.

## Unit Types

Referenced across `d2-gs` packet fields (`unit_type`) and `d2-items` (`NO_OWNER_TYPE`):

| Value | Name | Usage |
| --- | --- | --- |
| `0` | `Player` | Player characters |
| `1` | `Monster` | Monsters, NPCs, mercenaries, and summons |
| `2` | `Object` | Interactive world objects (waypoints, chests, shrines, doors, portals) |
| `3` | `Missile` | Projectiles and spell missiles |
| `4` | `Item` | Ground, equipped, inventory, and socketed items |
| `5` | `Tile` | Level warp / room entrance tiles |
| `6` | `NoOwner` (`NO_OWNER_TYPE`) | Sentinel owner type in `0x9D` owned-item frames with no owner unit |

## Mod Protocol Codes

### `PacketDirection` (`d2-mod::net`)

| ABI Value | Variant | Direction |
| --- | --- | --- |
| `0` | `C2S` | Client -> Server |
| `1` | `S2C` | Server -> Client |

### `PacketVerdict` (`d2-mod::net`)

| ABI Value | Variant | Meaning |
| --- | --- | --- |
| `0` | `Allow` | Forward/process unchanged (zero re-deserialization) |
| `1` | `Block` | Drop/suppress the packet completely |
| `2` | `Modify` | Replace with canonical binary ABI v1 bytes staged via `set_packet_output` and re-encode via `d2-gs` |

### `ModNetTarget` (`d2-mod::net`)

| `target_kind` | Variant | `target_id` | Direction |
| --- | --- | --- | --- |
| `0` | `Player(unit_id)` | Live player unit GUID | Server -> single client |
| `1` | `Broadcast` | `0` | Server -> all in-game clients |
| `2` | `Server` | `0` | Client -> server |

### `Phase` / `HookPhase`, `HookFlow` & `LogLevel`

| ABI Value | `Phase` Variant | Execution Order |
| --- | --- | --- |
| `0` | `Before` | Runs in strict `Before -> Replace -> After` order |
| `1` | `Replace` | Runs in strict `Before -> Replace -> After` order |
| `2` | `After` | Runs in strict `Before -> Replace -> After` order |

| `HookFlow` Variant | Meaning |
| --- | --- |
| `Continue` | Pass the (possibly mutated) payload to the next callback in order. |
| `Cancel` | Stop invoking remaining callbacks for this dispatch. |

| ABI Value | `LogLevel` Variant |
| --- | --- |
| `0` | `Error` |
| `1` | `Warn` |
| `2` | `Info` |
| `3` | `Debug` |

### `ModSide`, `TablePatchOp` & `ModRejectReason`

| `ModSide` (`mod.toml` `side`) | Behavior |
| --- | --- |
| `"both"` (`Both`) | Loaded on both client and server (default). |
| `"client"` (`Client`) | Client-only mod (ignored by dedicated/embedded `d2-server`). |
| `"server"` (`Server`) | Server-side mod. |

| `TablePatchOp` (`[[data_patches.tables]]` `op`) | Rust Variant |
| --- | --- |
| `"set"` | `Set` |
| `"add"` | `Add` |
| `"mul"` | `Mul` |
| `"append"` | `Append` |
| `"remove_row"` | `RemoveRow` |
| `"insert_row"` | `InsertRow` |

| Wire Code | `ModRejectReason` (`0xEB`) |
| --- | --- |
| `0` | `Missing` |
| `1` | `Outdated` |
| `2` | `InvalidVersion` |
| `3` | `ClientRefused` |

### D2R Extended Event & Mod Opcodes (`0xE0`-`0xEC`)

| Constant | Opcode | Source |
| --- | --- | --- |
| `TERROR_ZONE` | `0xE0` | `d2-gs::d2r_events` |
| `WARLOCK_STATE` | `0xE1` | `d2-gs::d2r_events` |
| `WARLOCK_SKILL_SUCCESS` | `0xE2` | `d2-gs::d2r_events` |
| `MONSTER_STATUS` | `0xE3` | `d2-gs::d2r_events` |
| `HIRELING_SPEEDS` | `0xE7` | `d2-gs::d2r_events` |
| `DIFFICULTY_SCALING` | `0xE8` | `d2-gs::d2r_events` |
| `MOD_MANIFEST` | `0xE9` | `d2-gs::d2r_mods` |
| `MOD_HANDSHAKE` | `0xEA` | `d2-gs::d2r_mods` |
| `MOD_REJECT` | `0xEB` | `d2-gs::d2r_mods` |
| `MOD_MESSAGE` | `0xEC` | `d2-gs::d2r_mods` |

## Capabilities

Extracted from `d2-proto/crates/d2-gs/src/d2r.rs`:

| Constant | Expression | Hex Mask | Bit |
| --- | --- | --- | --- |
| `CAP_NATIVE_TABLES` | `1` | `0x0001` | `0` |
| `CAP_NATIVE_SAVE` | `1 << 1` | `0x0002` | `1` |
| `CAP_TERROR_ZONES` | `1 << 2` | `0x0004` | `2` |
| `CAP_WARLOCK` | `1 << 3` | `0x0008` | `3` |
| `CAP_MONSTER_STATUS` | `1 << 4` | `0x0010` | `4` |
| `CAP_HIRELING_SPEEDS` | `1 << 7` | `0x0080` | `7` |
| `CAP_DIFFICULTY_SCALING` | `1 << 8` | `0x0100` | `8` |
| `CAP_MOD_PROTOCOL` | `1 << 9` | `0x0200` | `9` |
| `CAP_REALM_PROOF` | `1 << 10` | `0x0400` | `10` |
| `CAP_SHARED_STASH` | `1 << 6` | `0x0040` | `6` |

### Session Profile Constants

| Constant | Type | Value |
| --- | --- | --- |
| `PROFILE_LEN` | `usize` | `24` |
| `PROTOCOL_VERSION` | `u16` | `1` |
| `SAVE_VERSION` | `u32` | `105` |
| `LAYOUT_VERSION` | `u32` | `2` |

## Item Actions

Byte 1 of `0x9C` (`item_world`) and `0x9D` (`item_owned`), from `d2-items::items::ItemAction`:

| Code | Hex | Variant |
| --- | --- | --- |
| `0` | `0x00` | `AddToGround` |
| `1` | `0x01` | `GroundToCursor` |
| `2` | `0x02` | `DropToGround` |
| `3` | `0x03` | `OnGround` |
| `4` | `0x04` | `PutInContainer` |
| `5` | `0x05` | `RemoveFromContainer` |
| `6` | `0x06` | `Equip` |
| `7` | `0x07` | `IndirectlySwapBodyItem` |
| `8` | `0x08` | `Unequip` |
| `9` | `0x09` | `SwapBodyItem` |
| `10` | `0x0A` | `AddQuantity` |
| `11` | `0x0B` | `AddToShop` |
| `12` | `0x0C` | `RemoveFromShop` |
| `13` | `0x0D` | `SwapInContainer` |
| `14` | `0x0E` | `PutInBelt` |
| `15` | `0x0F` | `RemoveFromBelt` |
| `16` | `0x10` | `SwapInBelt` |
| `17` | `0x11` | `AutoUnequip` |
| `18` | `0x12` | `ToCursor` |
| `19` | `0x13` | `ItemInSocket` |
| `20` | `0x14` | `Unknown14` |
| `21` | `0x15` | `UpdateStats` |
| `22` | `0x16` | `Unknown16` |
| `23` | `0x17` | `WeaponSwitch` |

## Item Flags

### Wire `ItemFlags` (`d2-items::items::ItemFlags`)

| Constant | Hex Mask | Notes |
| --- | --- | --- |
| `NEW_ITEM` | `0x00000001` | - |
| `TARGET` | `0x00000002` | - |
| `TARGETING` | `0x00000004` | - |
| `DELETED` | `0x00000008` | - |
| `IDENTIFIED` | `0x00000010` | - |
| `QUANTITY` | `0x00000020` | - |
| `REMOVED_FROM_CONTAINER` | `0x00000020` | On a server RemoveFromContainer, this bit marks an item consumed in storage (classic 1.14d). |
| `SWITCH_IN` | `0x00000040` | - |
| `SWITCH_OUT` | `0x00000080` | - |
| `BROKEN` | `0x00000100` | - |
| `REPAIRED` | `0x00000200` | - |
| `SOCKETED` | `0x00000800` | - |
| `NO_SELL` | `0x00001000` | - |
| `IN_STORE` | `0x00002000` | - |
| `NO_EQUIP` | `0x00004000` | - |
| `NAMED` | `0x00008000` | - |
| `EAR` | `0x00010000` | - |
| `START_ITEM` | `0x00020000` | - |
| `INIT` | `0x00080000` | - |
| `COMPACT_SAVE` | `0x00200000` | - |
| `ETHEREAL` | `0x00400000` | - |
| `JUST_SAVED` | `0x00800000` | - |
| `PERSONALIZED` | `0x01000000` | - |
| `GAMBLE` | `0x02000000` | The low-quality flag: on the wire it marks a gamble preview (the reader clears it and stops after the code). |
| `RUNEWORD` | `0x04000000` | - |
| `ITEM` | `0x08000000` | - |

### Save Bitstream Flags (`d2-items::item_codec::F_*`)

| Constant | Hex Mask |
| --- | --- |
| `F_IDENTIFIED` | `0x00000010` |
| `F_SOCKETED` | `0x00000800` |
| `F_NEW` | `0x00002000` |
| `F_EAR` | `0x00010000` |
| `F_STARTER` | `0x00020000` |
| `F_COMPACT` | `0x00200000` |
| `F_ETHEREAL` | `0x00400000` |
| `F_JUSTSAVED` | `0x00800000` |
| `F_PERSONALIZED` | `0x01000000` |
| `F_LOWQUALITY` | `0x02000000` |
| `F_RUNEWORD` | `0x04000000` |

## Item Qualities

4-bit item quality field (`d2-items::item_codec::Q_*` and `d2-items::items::ItemQuality`):

| Value | Codec Constant | `ItemQuality` Variant |
| --- | --- | --- |
| `1` | `Q_LOW` | `Inferior` |
| `2` | `Q_NORMAL` | `Normal` |
| `3` | `Q_SUPERIOR` | `Superior` |
| `4` | `Q_MAGIC` | `Magic` |
| `5` | `Q_SET` | `Set` |
| `6` | `Q_RARE` | `Rare` |
| `7` | `Q_UNIQUE` | `Unique` |
| `8` | `Q_CRAFTED` | `Crafted` |
| `9` | `Q_TEMPERED` | `Tempered` |

## Item Modes

3-bit item animation/storage mode (`d2-items::item_codec::MODE_*` and `d2-items::items::ItemMode`):

| Value | Codec Constant | `ItemMode` Variant |
| --- | --- | --- |
| `0` | `MODE_STORED` | `Stored` |
| `1` | `MODE_EQUIP` | `Equip` |
| `2` | `MODE_BELT` | `InBelt` |
| `3` | `MODE_GROUND` | `OnGround` |
| `4` | - | `OnCursor` |
| `5` | `MODE_DROPPING` | `Dropping` |
| `6` | `MODE_SOCKETED` | `Socketed` |

### `BodyLoc` (4-bit Equipment Slot)

| Code | Variant |
| --- | --- |
| `0` | `None` |
| `1` | `Head` |
| `2` | `Neck` |
| `3` | `Torso` |
| `4` | `RightArm` |
| `5` | `LeftArm` |
| `6` | `RightRing` |
| `7` | `LeftRing` |
| `8` | `Belt` |
| `9` | `Feet` |
| `10` | `Gloves` |
| `11` | `SwitchRightArm` |
| `12` | `SwitchLeftArm` |

### `InvPage` (3-bit Wire Store Page Field)

Wire field `0` means no page; values `1..=6` map to:

| Wire Field | Variant | Notes |
| --- | --- | --- |
| `1` | `Inventory` | - |
| `2` | `TradeOffer` | Page 1: the trade partner's offer, display only. The server refuses a pick-up from it. |
| `3` | `Trade` | Page 2: our own trade grid. |
| `4` | `Cube` | - |
| `5` | `Stash` | - |
| `6` | `Belt` | - |

## Monster Rarity

### `MonsterRarity` (Automap 6-Tier) vs `UnitRarity` (Server Snapshot 5-Tier)

| Automap `MonsterRarity` (`u8` discriminant) | Server `WorldUnitSnapshot.rarity` (`u8`) |
| --- | --- |
| `0` (`Normal`) | `0` (`Normal`) |
| `1` (`Minion`) | `4` (`Minion`) |
| `2` (`Champion`) | `1` (`Champion`) |
| `3` (`Unique`) | `2` (`Unique`) |
| `4` (`SuperUnique`) | `3` (`SuperUnique`) |
| `5` (`Boss`) | `3` (`SuperUnique` / Boss class ID) |

### `SkillHand` / `CastHand` & `CastRepeat`

| Enum | Variants |
| --- | --- |
| `SkillHand` / `CastHand` | `Left`, `Right` |
| `CastRepeat` | `Press`, `Held` |

## Immunity Bits

> Spec (`d2r_monster_status.toml`, `0xE3`): Bits 0 through 5 indicate physical, magic, fire, lightning, cold and poison immunity, respectively. Bits 6 and 7 must be zero.

| Bit | Mask | Element / Damage Type |
| --- | --- | --- |
| `0` | `0x01` (`1 << 0`) | Physical |
| `1` | `0x02` (`1 << 1`) | Magic |
| `2` | `0x04` (`1 << 2`) | Fire |
| `3` | `0x08` (`1 << 3`) | Lightning |
| `4` | `0x10` (`1 << 4`) | Cold |
| `5` | `0x20` (`1 << 5`) | Poison |

## Classes, Difficulties and Editions

### `ClassId` (`0..=7`)

Classic classes `0..=6` from `d2-bnet::mcp_client::class` plus `WARLOCK_CLASS = 7` from `d2-save::d2r`:

| Class ID | Name | Edition Scope |
| --- | --- | --- |
| `0` | `Amazon` | Classic & Expansion |
| `1` | `Sorceress` | Classic & Expansion |
| `2` | `Necromancer` | Classic & Expansion |
| `3` | `Paladin` | Classic & Expansion |
| `4` | `Barbarian` | Classic & Expansion |
| `5` | `Druid` | Expansion (LoD) |
| `6` | `Assassin` | Expansion (LoD) |
| `7` | `Warlock` | Reign of the Warlock (Edition 3 / `CAP_WARLOCK`) |

### `Difficulty`

| In-Game `u8` | Name | MCP `CreateGame` Bits (`d2-bnet::mcp_client::difficulty`) |
| --- | --- | --- |
| `0` | Normal | `0x0000` |
| `1` | Nightmare | `0x1000` |
| `2` | Hell | `0x2000` |

### `Edition` (`d2-save::d2r::game_version`)

| Value | Constant | Description |
| --- | --- | --- |
| `1` | `CLASSIC` | A classic (not expansion) character. |
| `2` | `EXPANSION` | An expansion character. |
| `3` | `WARLOCK` | A character of the Reign of the Warlock expansion. |

### Character Status Flags (`d2-bnet::mcp_client::char_flags`)

| Constant | Hex Mask |
| --- | --- |
| `CLASSIC` | `0x00` |
| `HARDCORE` | `0x04` |
| `DEAD` | `0x08` |
| `EXPANSION` | `0x20` |
| `LADDER` | `0x40` |
