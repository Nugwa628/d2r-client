# Theorycrafter

`theorycrafter` is a bundled mod for private local games. It edits items and the hero inside the game, shows
damage numbers and a damage log, and gives the [Clanker](clanker.md) mod tools for all of it.

It is off by default. Turn it on with `Esc` -> **Mods** -> **Theorycrafter** before you host a game.

## Where it works

Only in a local TCP/IP game that this client hosts and that is not public. Joined games and realms are never
changed: the editor opens there to look things up, but every change is refused.

| Part | Where |
| --- | --- |
| Editor and tools | native plugin, `src/mods/theorycrafter/` |
| Game window side (hotkeys, numbers) | `src/presentation/window/theorycrafter.rs` |
| Applied damage | `mods/theorycrafter/server.wasm` in the local game server |

The server part writes each hit to the log of the server process, which the client that hosts the game reads. The
game's wire stays unchanged in every version. In somebody else's game there are no damage numbers.

## The editor

Open it with **Ctrl+Shift+E** or with the **EDIT** button beside the open inventory. A **right click** on an item opens
that item: in the inventory, worn, in the stash, the cube or the belt, or worn by the mercenary. A plain right click on a
potion, a scroll or the cube still uses it; **Ctrl + right click** opens these too.

Change both hotkeys in `Esc` -> **Options** -> **Controls**. "Edit Hovered Item" takes a right click with any
of Ctrl, Shift and Alt, another mouse button or a key. With a modifier it opens every item.

- **Items**: the worn items with their pictures, laid out like the inventory and with the other weapon set; below them
  what the mercenary wears and everything else that the hero carries. Then bases, uniques, set items and runewords with
  item classes and a search field. Change quality, affixes, sockets, runes, rolls, defense, durability and single
  stats. The preview shows the finished item and compares it with the worn one.
- **Hero**: level, attributes, points, gold and skills; breakpoints; stored builds that you can switch between.
- **Monsters**: life and resistances by difficulty and player count, time to kill, spawn, kill, travel.
- **Damage**: damage per second, by element and monster, biggest hit, and the log.
- **Settings**.

### Affixes

Magic, rare and crafted items show their prefixes on the left and their suffixes on the right, also when the hero
already owns the item. Each card has the affix's own stats and a field for every value it rolled, with the range of that
roll. **max** sets the best roll, **x** removes only this affix, and **+ prefix** and **+ suffix** add one. Click a name
to exchange the affix for another one. The rest of the item stays as it is.

A save stores which affixes an item has, but only the sum of their stats. When two affixes give the same stat, the
editor splits the sum in a way that fits both ranges and says that the split is estimated. The sums themselves are
exact, unless sockets or the recipe of a crafted item added to the same stat: then the editor says what it cannot tell
apart.

### When a change arrives

The game server owns a running character. With the [DevTools](devtools.md) mod on, simple items (base and quality) drop
beside the hero at once; spawning, travel and healing need it too. Exact items and hero values wait in a list.
**Apply: save and leave** ends the game; the changes are written when you enter it again. The client first copies the
save to `<name>.d2s.edited.<time>.bak`. If one change fails, the others are still applied and the chat names the reason.
A save that another program changed in the meantime is left as it is, and the game does not start until you choose the
character again: it would write the older state over the newer one. The check runs right before the file is replaced, but
another program that writes in that very moment can still be overwritten; the backup is the state before the edit.

A waiting change belongs to the item you chose, not to its place. When the item was moved, the change follows it. When it
was changed or is gone, the change is refused. What shows about the item only later, for example when you identify it,
counts too. Two items that look exactly the same cannot be told apart once they have left the client's sight, and
neither can an item that showed nothing but its type and quality before another one took over its place and its id.

Changes reach the character they were made for. The client applies them by itself when the save is byte for byte the one
that the last game wrote at its end. A 3.4 save also tells when the hero was created, and that is enough for changes that
do not depend on the items the hero has. Storing and loading a build do. In every other case they stay in the list and the chat says so: for a character
that was deleted and made again, for a save from another program or folder, for a hero who played on in a public game or
with the mod off, and after a game whose final save did not surely arrive after the hero left, or could not be written.
Enter the game and open the editor: it shows each of these changes and applies it only after **Use for this hero**. A change made for another edition
never fits. **Drop all** removes them.

The window and Clanker act only on the game in which they were asked. What arrives after that game has ended is refused,
also when the same hero plays again.

### Files for the game server

While the mod is on, it keeps its server part in `mods/theorycrafter`. It replaces only files that the client itself
wrote there, which it lists in `written-by-client.sha256`. When you have your own files there, they stay and the mod does
not switch on.

### Limits of the save formats

Each save format stores a value in a fixed number of bits. The editor takes every limit from the tables of that
format and refuses larger values instead of cutting them off. Some examples:

| Value | 1.14d save | 3.4 save |
| --- | --- | --- |
| One resistance on an item | 205 | 311 |
| Strength, dexterity, vitality, energy | 1023 | 1023 |

A 1.14d character needs the tables of your own classic installation. The client finds it in the registry or takes
its folder from `D2R_CLASSIC_DIR`. Characters without the expansion get no expansion items.

## With Clanker

This mod needs the bundled [Clanker](clanker.md) mod and switches it on with itself. It gives Clanker its
tools, so you can say "give me a perfect Shako", "spawn ten cows" (with DevTools) or "how much cast rate to the next step?".

These talks start with one click:

| Button | Where |
| --- | --- |
| Check my hero | Hero tab, Clanker |
| Plan a build, Find an upgrade | Hero tab, Clanker; you finish the sentence |
| Ask Clanker to explain my damage | Damage tab, Clanker |
| Ask Clanker about it | Items tab, for the chosen item |

Tools, all with `theorycrafter_` in front: `search`, `lookup`, `table_rows`, `monster`, `experience`, `breakpoints`,
`time_to_kill`, `hero_status`, `hero_items`, `preview_item`, `create_item`, `modify_item`, `copy_item`,
`delete_item`, `edit_hero`, `builds`, `pending_changes`, `nearby_monsters`, `damage_report`.

Everything that changes the running game, such as spawning, travel and healing, comes from the
[DevTools](devtools.md) mod. Without it the editor still applies all changes between games.
