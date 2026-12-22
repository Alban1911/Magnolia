<p align="center">
  <img src="assets/magnolia.png" width="96" height="96" alt="Magnolia logo" />
</p>

<h1 align="center">Magnolia</h1>

<p align="center">
  A Windows mod manager for League of Legends that loads nothing into the game.<br/>
  Skins, maps, UI, fonts, sounds, announcers &middot; many mods at once &middot; one click back to stock
</p>

---

Magnolia puts mods into the game's own signed archives, without changing the signatures and without a DLL. The game
starts as usual. When you stop the patcher, the original files are put back.

It is also a research project: [How League's WADs behave](docs/wad-findings.md) lists what we found out about the game's
archives and its integrity checks, with the proof. Magnolia is what we built on it.

> [!WARNING]
> Magnolia changes files of the game. Riot does not endorse it, and custom content may be against the rules of the
> game. Use it at your own risk.

## Install

Needs **Windows 10 or 11** (with the WebView2 Runtime, already there on most PCs) and an installed League of Legends.

Download `Magnolia_Setup_x.y.z.exe` from the [latest release](https://github.com/Alban1911/Magnolia/releases/latest) and
run it. It is signed, installs for your Windows account only and needs no administrator rights. To build it yourself, see
[CONTRIBUTING.md](CONTRIBUTING.md).

## Use

1. In **Settings** (gear button), check the League folder (the `Game` folder, with `DATA\FINAL` inside) and tick the
   game modes you play.
2. Drop `.fantome` or `.modpkg` files into the window, or click **Import mod**. Choose a category for each: it only
   sorts the library.
3. Click **Start Patcher**, turn on the mods you want, and play.
4. Click **Patcher ON** to stop. The stock files are restored.

- **Close the match** (`League of Legends.exe`) before you turn mods on or off or stop the patcher. The client may stay
  open.
- **The mods stay in the game** when you close Magnolia, until you stop the patcher.
- The gear on a mod's card renames it, changes its category, shows its notes, and for skins picks the stock skin to
  replace.

## What to expect

**A mod is installed completely or not at all.** Magnolia checks each new mod in the background and says on its card why
it can't be installed. Whatever is still left out is listed in the mod's notes:

- files that neither the mod nor the game uses;
- textures of a pack that have no place in the game;
- the few pictures a newer mod also changes.

**Two mods for the same thing.** The one turned on last wins and the other is turned off, with a message. If they only
share a few pictures (at most a quarter of the older mod's files), both stay on.

**Texture quality.** When a mod doesn't fit, Magnolia lowers the quality of its textures, as little as needed; the notes
list each one. Turn off *Lower texture quality when a mod doesn't fit* to have such a mod refused instead. Texture packs
too large for the game are always resized to the game's own sizes.

**Game modes.** Mods are checked against every mode you tick: Summoner's Rift, ARAM, Arena and event modes. If a mod may
break a mode you unticked, Magnolia warns you: stop the patcher before playing that mode. TFT runs on another engine and
is never affected.

**League updates.** A patch or a repair puts stock files back over your mods. Open Magnolia afterwards: it says so and
checks its data again. Stop and start the patcher to put the mods back. If something looks wrong in the game, stop the
patcher, or use *Repair* in the Riot client: it brings back the stock files.

### Limits

- Space is limited. When a set of mods needs more than there is, the newest ones that don't fit are turned off, with the
  reason.
- Only the base layer of a mod with optional layers is installed.
- Custom shaders must include their DirectX 11 files, and there is room for about thirty.
- A mod made for an older patch can be out of date. Magnolia reports files that no longer match the game, but can't
  update them.
- Some data about the game comes from the French and English clients. Other languages work, with a little less space.

## Files and network

| What | Where |
| --- | --- |
| Library, settings, backups | `%LOCALAPPDATA%\Magnolia`, or a folder named `.state` beside the exe if there is one (portable) |
| Downloads | the `cache` folder in there |

To uninstall, **stop the patcher first**, then remove Magnolia in the Windows settings. Your library and settings stay in
that folder: delete it if you don't want them.

Magnolia connects to:

- **Riot's CDN** for the older game archives that lend their space to mods (5 to 190 MB each, only when a mod needs one);
- **Riot's Data Dragon** for the picture of skins that have none;
- **GitHub** for the list of League patches, only with *Also search newer patches*;
- **Google Fonts** for the font of the window.

It never uploads your mods or anything about you.

## More

- [How League's WADs behave](docs/wad-findings.md): the findings, each with its proof
- [How it works](docs/how-it-works.md): what Magnolia does with them
- [Contributing](CONTRIBUTING.md): report a mod that doesn't work, build, change the code
- [MIT license](LICENSE)

Magnolia isn't endorsed by Riot Games and doesn't reflect the views or opinions of Riot Games or anyone officially
involved in producing or managing Riot Games properties. Riot Games and League of Legends are trademarks of Riot Games,
Inc.
