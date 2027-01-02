# How it works

League keeps its files in archives (`.wad.client`, "WADs") and checks them while it loads. Magnolia puts mods into those
archives in a way that passes every check, without touching the game's program or memory.

[How League's WADs behave](wad-findings.md) lists what we found out about them, with the proof. This page is what Magnolia
makes of it.

## Staying within the checks

A WAD starts with a signed table of contents (TOC). For every file it gives the hash of the path, the size and the checksum
of the stored data. Magnolia writes mod data over existing files, and calls such a place a **slot**.

| The game checks | Magnolia |
| --- | --- |
| the [signature](wad-findings.md#1-the-signature-covers-the-toc-and-only-the-toc) of each TOC | Never changes a TOC. Only mounts other WADs if Riot signed them. |
| the [checksum](wad-findings.md#3-the-data-of-a-file-is-checked-when-it-is-read) of each file it reads | Fills each slot so that its size and checksum stay what the TOC says. |
| that [two WADs agree](wad-findings.md#4-two-wads-must-agree-on-the-files-they-share) on the files they share | Compares each container with every WAD it can meet. |

Files stored raw (type 0) or compressed (type 3) can be slots. Those stored in [pieces](wad-findings.md#9-a-wad-keeps-the-list-of-its-pieces-under-its-own-name)
(type 4) are never written.

If a check fails anyway, the game stops with *Installation is corrupt* and the Riot client repairs the files. The error code
is in `Logs\GameLogs\<date>\*_r3dlog.txt`. Magnolia copies those lines into its own log.

## Where a file goes

1. **In place.** A file that fits the slot of the stock file it replaces is written there.
2. **Containers.** Older Riot-signed WADs, mounted over one of three WADs the game can do without. At most three are
   mounted, and no other WAD is ever replaced.
3. **Unused TFT files.** TFT moved to another engine, but its files are still in WADs that League loads. About 10,000 of
   them are free slots: their path is known to be TFT's, no League file names them, and no other file shares their data.
   They need no container, and none is mounted when they are enough.

| Mount | Opened | What it holds normally |
| --- | ---: | --- |
| `Audio.wad.client` | 5th | nothing |
| `Maps/Shipping/Common.<language>.wad.client` | 12th | old emote and event voice-over |
| `UI.<language>.wad.client` | 10th | the Victory and Defeat banners, missing while a mod uses it (Magnolia says so) |

A container has to take the place of another WAD, because the game only opens
[those on its list](wad-findings.md#6-a-fixed-list-in-a-fixed-order).

## Making a file fit

A slot has two limits: the stored size and the unpacked size. The file must respect both, and is then filled up to exactly
those sizes and that checksum (`src/packing`).

- **Smaller first.** A file too large for its own slot gets its smaller lossless form, if it has one. It is compressed at
  Zstandard level 3, and up to level 22 only when needed.
- **Padding by format.** Most formats ignore added bytes. BINs get an unused object, skeletons and animations get the new
  size in their header, and sound banks a longer header.
- **Raw slots** only take formats that were seen to work there in the game. Textures become DDS, because the game reads
  TEX files from the end.
- **Quality** is only lowered when a mod doesn't fit otherwise, and as little as possible: first the compressed format of
  the game's own textures, then smaller sizes, the largest files first, then a growing share of the rest, starting with the
  textures that lose the least detail. The user can turn this off. Texture packs too large for the game are the exception:
  they always get the game's own sizes.

## When a file moves

A file in another slot has another path, so everything that names it must follow:

1. Magnolia makes up a path that has the hash of the slot, with the right file extension.
2. It looks for the old path in every property file (BIN) of the mod and of every WAD in the modes you play.
3. It rewrites those BINs, and puts each in its own slot. One that has become too large goes to another slot, and a small
   **stub** that only links to it takes its place. A few slots have no room for the usual stub (262 bytes compressed, for
   instance). They get a smaller one, whose link is only 14 characters long. Such a short path exists for about one slot
   in 50, so the BIN goes to one of those.
4. A skin or map BIN that no slot can hold is split into several that link to each other.
5. The BIN of a companion whose slot is too small even for that stub stays as it is. The champion's skin BIN loads the
   new version before and after it.

If a BIN that must follow can't be changed, the mod is refused. Before anything is written, every path in the new BINs is
looked up again in the game as it will be. One that worked before and no longer does, or that still leads to the stock
file, stops the installation.

## Special cases

- **Startup files.** The game reads [`Bootstrap`](wad-findings.md#7-bootstrap-is-alone-for-two-seconds) before any container
  is open, so nothing there may need one. A startup font too large for its place takes the place of another font the mod
  replaces there, and the font settings follow.
- **Custom shaders** (DirectX 11) go into unused TFT shaders of the same kind, and the mod's shader definitions name
  those. One that an installed mod or a League file uses is never overwritten.
- **Mods for many skins.** Every skin BIN of a mod goes to the skin it was made for. A mod that looks the same on all
  skins of a champion has nearly the same BIN for each, too large for most of their slots. What they have in common goes
  into one BIN that all of them link, as in the game's own skins, and what is left is small.
- **Mods made for an older patch.** A BIN says the type of each value. The game skips a value whose type is not the one
  it expects, and a skin without its animation files crashes it. Magnolia learns the types from the installed game's own
  BINs (each field has the same one everywhere) and converts what the mod has with another: mostly file names, which are
  hashes now.
- **Renamed shared BINs.** The game keeps what several skins have in common in a BIN named after all of them, so a new
  skin gives it another name. Links to a BIN that is gone are removed. A skin that then asks for an object nothing loads
  gets a link to the BIN of its champion that has it now.
- **Renamed files.** Many file names used to have a tag (`smoke.skins_ahri_hol.tex`) that the game no longer uses. A path
  that leads nowhere is looked for without its tag in the same folder. A missing texture may also be one of the same name
  that the mod uses elsewhere, or that all champions share, if every one of that name is the same picture. When the game
  doesn't load the file together with the mod, the mod gets a copy of it.
- **Renamed spells.** The `entries:` of a `game_data.yaml` name the objects they change. A spell that is no longer there
  under that name is looked for by its script name in the BIN of its champion. If it is gone, only the edits that need it
  are left out.
- **Edits without a BIN.** A mod may only say what it changes in the game's BINs, in a `game_data.yaml` or in the data of
  a `.modpkg`. It names a BIN (`target:`) or the objects to change (`entries:`). For those, Magnolia reads which objects
  every BIN of the game has, once per patch, and edits each BIN that has one of them.
- **Files only scripts name.** Compiled Lua scripts name some icons, and nothing can be rewritten there. Such a texture
  stays at its own path: when it doesn't fit its slot, it is encoded again at the size of the game's own, with as little
  loss as needed. When a BIN names it too, as for an ability that is also a buff, the BIN gets the texture as it is from
  another slot, and only the scripts get the one that fits.
- **Custom-named WADs.** Some `.fantome` mods name their WAD folders after the mod (such as `VO.wad.client` or a
  creator-tagged name) instead of the game's own WAD. Magnolia matches any unrecognized WAD folder to the installed WAD
  with the most overlapping file paths in memory, without changing the mod file.
- **Copies in map WADs.** Map WADs hold copies of champion files. They are changed together.
- **Edited BINs.** When a `game_data.yaml` edits a map BIN that also names a file that moves, the edited BIN is treated like
  a file of the mod.
- **Shared data.** Some stock files share their stored data. When a mod changes one and ships the other unchanged, the
  unchanged one follows.
- **Sound banks** that move get the ID their new path implies, and every bank that loads them by ID — including stock
  banks — is pulled in and updated to follow (both its Play actions and its `STID` string table). Only a stock bank loaded
  in games without the moved bank is refused.

## Which containers are safe

Every candidate is compared with the installed game, from its TOC alone (up to 110 KB to download):

1. **Same key.** Riot's empty WADs are identical when signed with the same key, so comparing one of the candidate's patch
   with an installed one is enough. The report says when a key could not be compared.
2. **No conflict.** Each path it shares with a WAD of a mode you play must have the same checksum and unpacked size. Every
   champion counts, since any can be in the match.
3. **No type 4 file** that a WAD opened before it (or at an unknown time) also has: the game would look for its pieces under
   the wrong name.
4. **Free slots.** Type 0 or 3, with data of their own, at a path that no WAD of those modes has and that the game doesn't
   open by itself.
5. **Pairs.** Two containers used together must agree in the same way.

This runs at the first start, after a League update or repair, and when the language or the modes change. The downloaded
file is checked again before it is used: its size, its TOC, and the checksum of every file in it.

**Settings > Containers > Refresh** repeats the check; the tip beside it names the full report, with the reason for every
container that can't be used. *Also search newer patches* looks for more candidates.

## Several mods

Each mod is split into parts: one per champion (its skins, with the character's companions, such as Tibbers), one for its
`game_data.yaml`, one for its shaders, and one for all other files.

1. Each mod is planned alone. One that can't be installed is left out.
2. Mods that write the same stock file are compared:
   - If they change different things about it (one edits a BIN, the other moved a file this BIN names), they are planned
     again as one mod: the files of both, and the edits of both `game_data.yaml`. This is done in memory, from the mod
     files and the installed game, so nothing has to be redone by hand after a patch.
   - If they only share a few pictures, both stay, with those of the newer mod.
   - Otherwise the one turned on last stays.
3. All files that need a slot go into one pool. Magnolia tries the fewest containers first, and among those the mounts that
   matter least, then the smallest download. The files with the fewest possible slots get theirs first, and others move if
   needed. If it finds no place for a file, there is none in those containers.
4. Each part is planned for real in exactly those slots. Only a set of mods for which all of this works is installed.

A new mod uses what the others left free. Only when that isn't enough is the whole set planned and applied again; if that
fails, the mods from before are put back. The order in which mods are turned on only matters for step 2.

When the room runs out, quality is lowered in as few mods as possible, starting with one that is lowered already. A mod
turned off is taken out alone: the others stay as they are, unless one of them can now look clearly better.

## Names on the loading screen

The game takes the name of a skin from its texts, one file for all of them (`lol.stringtable`, 24 MB). For the base skin
that is the name of the champion, which the chat shows too. So Magnolia changes two things:

- **The texts.** The name of each skin that is in the game goes into one slot all mods share, and comes out with them.
  Compressing this file so that it fits takes some ten seconds, so that is done once per version of the game, in the
  background and not during a match, with an uncompressed piece left open for the names. Writing a name only fills that
  piece. The texts for other skins stay as they are. Room is won by storing a text that another one ends with only once.
- **The record of the champion**, for a base skin. It names the text the chat shows. It gets one of its own, which Magnolia
  adds with the name the champion had. The record doesn't fit its slot then, and goes where other files that don't fit go.

A name never costs anything else: a skin goes in without it when the texts aren't ready yet, when another mod changes the
same file, or when there is no room, and its notes say so. A mod that changes several champions is no skin, and gives no
name. A mod that brings the texts of the game itself keeps them. A base skin that was picked in champion select before the
texts were ready stays without its name until it goes in again.

## Writing and restoring

Each part is written in this order:

1. A container is copied to Magnolia's folder and filled there.
2. The stock WADs and slots that will change are backed up, and the backup of a WAD is read back and compared (SHA-256).
3. The change is recorded in `active_state.json`.
4. Only then is the game changed: the container takes the place of the stock WAD in one step (a hard link, or a copy on
   another drive), and slots are written in place.

After a crash, the next start can therefore restore everything. A backup is only written back over exactly what Magnolia
wrote (SHA-256): files that a League update replaced meanwhile are left alone.

The Riot client compares the game with its list of files when the user presses *Play*, and the League client does it once
more, some ten seconds after it opened. Both put stock files back over the mods. While the patcher is on, Magnolia looks
every two seconds whether the files it changed were written to. If they no longer hold the mods, the page says so, and the
mods are written again once the League client's log says that it is done. Sooner, they would only be taken out again.
If a match starts first, they wait for its end.

Closing Magnolia restores everything too, unless the user turned that off. The window is gone at once and the program ends
once the files are back, which waits for the end of a match. When Windows shuts down, Magnolia asks it to wait, and is
closed after League.

Only one Magnolia runs at a time. A copy with its own state folder refuses a game that another copy has mods in. Nothing is
written while a match is open.

The window is a page served by Magnolia itself. Only this computer can reach it, and other web pages can't use it.

## Champion select

Optional, and the only part that runs in a program of Riot: the League client, which is a web page in a browser of its own
(CEF). Never in the game.

**Getting in.** Windows can start another program in place of one (*Image File Execution Options*). While Magnolia is open,
that is `magnolia_client.dll` for `LeagueClientUx.exe`: it starts the client, and loads itself into it and into the processes
that show its pages. Changing that setting takes an administrator. A second Magnolia with those rights does only this: it
registers the DLL beside it, and takes it out when the first one ends, also after a crash. After a power cut the entry stays;
without a running Magnolia the DLL then starts the client and does nothing else.

**Getting out.** A client that is open starts its window again to get the DLL, and to get rid of it when Magnolia closes, or
to get the one of a newer Magnolia. Before, Magnolia asks the client what the player is at, and waits while that is a queue,
a champion select or a match. After a crash of Magnolia the DLL stays in the client until that closes, and does nothing.

**In the client.** The DLL replaces addresses in the import tables of the client, no code. It adds a script to the page of
the client, and answers that page under `https://magnolia`: the list of skins, their pictures, and the questions it hands to
Magnolia through a named pipe.

**Picking.** A custom skin gets a number Riot does not use (`champion * 1000 + 900` and up). The client shows it like its own.
When the player picks it, the script asks Riot's server for the official skin it replaces instead, one the player owns, so the
server never hears of a custom number. Magnolia installs the skin meanwhile. A pick that comes too late, or can't be
installed, falls back to the official skin. Nothing is written into the champion select; Magnolia says why.

**Always on.** What does not depend on a pick, skins set to *Always* and all other mods, goes in as soon as *Champ Select* is
on: the patcher starts by itself, and again with Magnolia. If the League client is not open yet, it waits for that, as after
a check of the Riot client; and for the end of a match.

**Ready before the pick.** Only with *Champ Select* on. The client itself waits half a second before it selects a skin; the script tells Magnolia as soon
as one stays in the centre. And most of the work is done by then: when the player has or hovers a champion, Magnolia reads
and plans its custom skins one after the other, and keeps the finished bytes in memory (768 MB at most) and the containers in
`ahead` in the state folder (about 1 GB at most). No game file changes for that. A pick then only makes the backups and
writes. What was made ready is used when nothing it depends on changed: the game, the mods that are on and their files, the
settings, and the mods already in the game. Else the pick is planned as usual, and is too late sooner. All of it is gone when champion select is over.
