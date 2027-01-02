# How League's WADs behave

What we found out about League's archives (`.wad.client`, "WADs") and the checks the game makes on them. Magnolia is what we
built on it: [How it works](how-it-works.md) shows the result.

Only what is proven is listed, and each finding says how:

- **Measured** on all 394 WADs of patch 16.24 (French client).
- **Tested** in the game: one thing was changed, the game was started, and its log was read. Patch 16.23 for the tests of
  December 7, 2026, and 16.24 for the later ones.

## The file

| Bytes | Content |
| --- | --- |
| 0-3 | `RW`, then the format: 3 and 4 |
| 4-259 | signature |
| 260-267 | checksum of the table of contents |
| 268-271 | number of files |
| from 272 | table of contents (TOC): 32 bytes per file, sorted by path hash |
| anywhere after | the stored data of the files |

One entry of the TOC (all numbers are little-endian):

| Bytes | Content |
| --- | --- |
| 0-7 | XXH64 of the path, in lowercase |
| 8-11 | where the data starts |
| 12-15 | stored size |
| 16-19 | unpacked size |
| 20 | low half: storage type; high half: number of pieces |
| 21-23 | index of the first piece (byte 21 is the highest) |
| 24-31 | XXH3-64 of the stored data |

| Type | Stored as | Files |
| --- | --- | ---: |
| 0 | raw | 17,640 |
| 3 | compressed with Zstandard | 464,239 |
| 4 | compressed in pieces ("subchunks") | 461,292 |

## What the game checks

| Check | When | Error in the log |
| --- | --- | --- |
| [Signature](#1-the-signature-covers-the-toc-and-only-the-toc) | a WAD is opened | `ALE-18967993`, *WadFile mount failed*, *Corrupt* |
| [Same file in two WADs](#4-two-wads-must-agree-on-the-files-they-share) | the second WAD is opened | `ALE-18967994`, *WadFile mount failed*, *Inconsistent* |
| [Checksum of a file](#3-the-data-of-a-file-is-checked-when-it-is-read) | the file is read | `ALE-9D171D1D`, *WadFile chunk verification failed* |

### 1. The signature covers the TOC, and only the TOC

It is RSA-2048 (PKCS#1 v1.5) over the SHA-256 of the TOC bytes. The public key is in `LeagueClient.exe`.

- **Measured:** it verifies on 394 of 394 WADs that way.
- **Tested** (December 7, 11 and 17): one changed byte in the signature, or in any of three fields of a TOC entry, and the
  WAD is refused. Correcting the header checksum doesn't help. A WAD declared as format 3.0, with an empty signature, is
  refused too.
- **In Magnolia:** a TOC is never changed.

### 2. The signature is not tied to a name or a patch

One key signed every installed WAD, and Riot has used it since patch 13.3. An older WAD opens under the name of another one.

- **Measured:** the key also verifies 66 more WADs, from 33 patches between 13.3 and 16.24. One from patch 12.23 has another
  key.
- **Tested** (December 11, 12 and 17): `TFTSet10` of the installed game, `Lux` of patch 14.1 and the French voices of Zilean
  of patch 14.12, each in the place of `Audio.wad.client`. The game loaded normally.
- **In Magnolia:** older WADs lend their space to mods (containers).

### 3. The data of a file is checked when it is read

The stored data must have the checksum its TOC entry says. The game doesn't check a whole WAD when it opens it.

- **Measured:** all 943,171 files match. In a trace of the game starting (December 13), it opened the 2.5 GB `Map11` and was
  at the next WAD 8 ms later: too soon to have read it all.
- **Tested** (December 7 and 17): the same skin file, compressed differently. The WAD opened, and the game stopped when it
  read that file.
- **In Magnolia:** each file it writes has the size and the checksum the TOC says.

### 4. Two WADs must agree on the files they share

The same path in two open WADs must have the same checksum, or the game refuses the second WAD.

- **Measured:** 56,649 paths are in more than one installed WAD. None differs in checksum or unpacked size.
- **Tested** (December 12 and 17): `Map21` of patch 14.1 and `Ahri` of patch 13.3 in the place of `Audio.wad.client`. Both
  have a valid signature, and both stopped the game. For the second, the log names the current `Ahri`, which is opened
  later.
- **In Magnolia:** each container is compared with every WAD it can meet.

### 5. A failed check starts a repair

The game writes a file named `SOFT_REPAIR` in the League folder and closes. The Riot client then puts the stock file back.

- **Tested** (December 7): twice, within 17 and 30 seconds. Both changed files had stayed in place until the game itself read
  them.
- **In Magnolia:** a backup is only written back over what Magnolia wrote, so a repaired file is left alone.

## How the game opens WADs

### 6. A fixed list, in a fixed order

`Bootstrap` first, 11 more WADs that are the same in every match, those of the map, then those of the champions, the
player's own first. WADs that aren't on the list and loose files are ignored.

- **Tested** (December 11 and 13): two traces of the files the game opens, in the practice tool and in a match with three
  champions. A loose file (December 17) at the path of a skin changed nothing.
- **In Magnolia:** a container has to take the place of a WAD on the list. Three can be spared.

### 7. `Bootstrap` is alone for two seconds

The game opens it 1.9 seconds before the next WAD and reads the font settings from it. It doesn't read them again from the
WADs that come later.

- **Tested** (December 13 and 22): the trace; and a font changed in `UI` only didn't show, while the same font changed in
  `Bootstrap` too did.
- **In Magnolia:** startup files never depend on a container.

### 8. The name of a file in a WAD doesn't matter

The game only computes the hash of the path it is given. It never asks what else the slot was for.

- **Tested** (December 13): 40 textures of a skin in slots of an old shader WAD, under made-up paths with the right hashes.
  All of them showed.
- **In Magnolia:** any free slot can hold any file.

### 9. A WAD keeps the list of its pieces under its own name

Each WAD with type 4 files holds a list of their pieces, 16 bytes each: stored size, unpacked size, XXH3-64. The path of the
list is the WAD's own, ending in `.wad.subchunktoc`. Such a WAD doesn't fully work in the place of another one.

- **Measured:** all 196 WADs with such files have the list under their own name. The sizes add up for all 461,292 files, and
  all 1,174,472 pieces match. In `Companions`, 5,726 files need the third byte of the index.
- **Tested** (December 13): `Map22` in the place of `Audio.wad.client` opened, but the effects of the Precision runes were
  broken.
- **In Magnolia:** type 4 files are never written, and containers that would serve the wrong ones are refused.

## Findings Magnolia doesn't use

### 10. The header checksum and the format number are not protected

The header checksum is the XXH64 of the TOC entries, sorted by where their data starts, then by stored size. The game doesn't
check it.

- **Measured:** it matches on 394 of 394 installed WADs, and on 67 of 67 others, from patch 12.23 on.
- **Tested** (December 17): with one byte of it changed, the game loaded normally. With the format set to 3.0 the WAD still
  opened, and its files were still checked.

### 11. An old WAD lacks what the game needs today

- **Tested** (December 17): `Ahri` of the patch before worked. That of patch 16.12 opened, then the game stopped with
  `ALE-9B39AA45`, *Missing data*: 2,470 files of today's version aren't in it.

## The texts of the game

### 12. The loading screen and the chat find the name of a champion in different ways

The loading screen and the scoreboard show the text `game_character_displayname_<Champion>` for the base skin. The chat
shows the text named in the champion's record (`data/characters/<champion>/<champion>.bin`), which for most champions is the
same one.

- **Tested** (January 2, 2027): with only that text of Talon changed, all three showed the new one. With the record naming
  another text too, one added to the file, the chat showed that one, and the loading screen and the scoreboard still the
  first. A text added for a skin number 0, named like those of the other skins, showed nowhere.
- **In Magnolia:** the name of a custom base skin goes into the first text, and the record names one with the name of the
  champion.
