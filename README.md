<p align="center">
  <img src="assets/magnolia.png" width="96" height="96" alt="Magnolia logo" />
</p>

<h1 align="center">Magnolia</h1>

<p align="center">
  A Windows mod manager for League of Legends that loads nothing into the game.<br/>
  Skins, maps, UI, fonts, sounds, announcers &middot; many mods at once &middot; one click back to stock
</p>

<p align="center">
  <a href="https://discord.gg/p28UYChFns">
    <img src="https://img.shields.io/discord/1585666666409361481?style=flat&logo=discord&logoColor=f2a2b8&label=Discord&labelColor=22191e&color=e4839f" alt="Join Magnolia on Discord" />
  </a>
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

**Updates.** Magnolia tells you when a new version is out. *Update* downloads its setup, checks that it is signed by the
same publisher, installs it and opens Magnolia again. A copy that no setup installed only shows the download page.

## Use

1. In **Settings** (gear button), check the League folder (the `Game` folder, with `DATA\FINAL` inside) and tick the
   game modes you play.
2. Drop `.fantome` or `.modpkg` files into the window, or click **Import mod**. A folder dropped there adds every mod
   in it and in its subfolders; its other files are left alone. Choose a category for each: it only sorts the library.
3. Click **Start Patcher**, turn on the mods you want, and play.
4. Click **Patcher ON** to stop, or close Magnolia. The stock files are restored.

- **Close the match** (`League of Legends.exe`) before you turn mods on or off or stop the patcher. The client may stay
  open.
- **Leave Magnolia open while you play**, minimized if you like. When it closes or Windows shuts down, it stops the patcher
  first; closed during a match, it does so after the match. After a power cut, it does so at the next start. To keep the
  mods in the game until you stop the patcher, turn off *Stop the patcher when Magnolia closes* in Settings.
- **The first start and the first one after a League update take longer**: Magnolia reads the game's files once, in under
  a minute on an SSD and in some minutes on a hard disk. The button at the top shows how far it is.
- **A skin mod shows on the skins it was made for**: most replace the default skin of the champion, some every skin.
- **The loading screen and the scoreboard show the skin's name**, as it is called in Magnolia. The chat keeps that of the
  champion. A mod for several skins gives all of them its name; one for several champions, none. Only you see it. Magnolia
  prepares this in the background the first time, and again after a League update.
- **Search** (Ctrl+F) finds mods by name, author or champion, in the category that is open.
- **Champ Select** (the switch at the top) shows your custom skins in the League client: see [below](#skins-in-champion-select).
- The gear on a mod's card renames it, changes its category and shows its notes.

## What to expect

**A mod is installed completely or not at all.** Magnolia checks each new mod in the background and says on its card why
it can't be installed. Whatever is still left out is listed in the mod's notes:

- files that neither the mod nor the game uses;
- textures of a pack that have no place in the game;
- the few pictures a newer mod also changes.

**Mods that change the same files.** If they change different things, both stay on: a retexture works on top of a map mod,
for example. If they change the same thing, the one turned on last wins and the other is turned off, with a message. A few
shared pictures (at most a quarter of the older mod's files) are taken from the newer mod, and both stay on.

**Texture quality.** When a mod doesn't fit, Magnolia lowers the quality of its textures, as little as needed; the notes
list each one. Turn off *Lower texture quality when a mod doesn't fit* to have such a mod refused instead. Texture packs
too large for the game are always resized to the game's own sizes.

**Mods made for an older patch.** Riot changes how skin files are written, which can crash the game or remove effects.
Magnolia repairs such a mod each time it installs it, from the files of the installed game: data whose type has changed,
files and spells that have another name now, and textures of a size graphics cards refuse. The mod file stays as it is.
After every League update all mods are checked again. The card of such a mod says *Repaired*, or *Outdated* when something
in it can't be repaired: look for a newer version then.

**Game modes.** Mods are checked against every mode you tick: Summoner's Rift, ARAM, Arena and event modes. If a mod may
break a mode you unticked, Magnolia warns you: stop the patcher before playing that mode. TFT runs on another engine and
is never affected.

**The Riot client's check.** When you press *Play*, the Riot client puts the original files back, and you may have to press
it a second time. Leave the patcher on: Magnolia notices, and puts your mods in again once the League client is open. The
same goes for League updates. If something looks wrong in the game, stop the patcher, or use *Repair* in the Riot client:
it brings back the stock files.

### Skins in champion select

With **Champ Select** on, the skins you turned on in Magnolia appear in the champion select of the League client, after the
official ones. Pick one there, and only that one goes into the game; the others are only offered. A skin set to *Always* is
in the game whether you pick it or not. You choose that on
its picture: *Off*, *Champ Select* or *Always*.

- The patcher starts by itself with it, and again when you open Magnolia: skins set to *Always* and your other mods, such
  as maps, go in without waiting for a pick, as soon as the League client is open. If you stop the patcher, they stay out
  until you start it again or pick a skin.
- A custom skin replaces an official one. It is offered when you own one it replaces; the base skin counts.
- Magnolia prepares the custom skins of your champion while you choose, which takes some memory and processor time then. A
  pick is in the game within about a second; one made before its skin is prepared takes a few seconds.
- A prepared skin can be picked, or taken back, until two seconds before the end of champion select; any other until ten
  seconds before it, or four in a short one. If it can't be installed, the official skin is selected again, and
  Magnolia says why.
- It works in modes with a normal champion select. Swiftplay has none.
- **Windows asks for your permission** when you turn it on, and at each start of Magnolia while it is on. Magnolia registers
  itself for the start of the League client, and takes that out again when it closes. Until then, League may not start for
  another Windows user of the same PC.
- The window of an open League client starts again, once when you turn this on and once when you turn it off or close
  Magnolia, so that nothing of Magnolia stays in it. That never happens in a queue, champion select or match: Magnolia waits
  until you are out of it, in the background if you closed it.

This is the only part of Magnolia that runs inside a program of Riot: it loads `magnolia_client.dll` into the **League
client**, never into the game. Other tools that do the same, such as Pengu Loader, can't be on at the same time. Leave it off
if you don't want that; everything else works without it.

### Limits

- Space is limited. When a set of mods needs more than there is, the newest ones that don't fit are turned off, with the
  reason.
- Only the base layer of a mod with optional layers is installed.
- Custom shaders must include their DirectX 11 files, and there is room for about thirty.
- Some data about the game comes from the French and English clients. Other languages work, with a little less space.

## Files and network

| What | Where |
| --- | --- |
| Library, settings, backups | `%LOCALAPPDATA%\Magnolia`, or a folder named `.state` beside the exe if there is one (portable) |
| Downloads | the `cache` folder in there |
| Log: what was done, what went wrong, how the last match ended | `magnolia.log` in there (**Settings > Log**) |

To uninstall, **close Magnolia first** (it refuses while mods are in the game), then remove it in the Windows settings.
Your library and settings stay in that folder: delete it if you don't want them.

Magnolia connects to:

- **Riot's CDN** for the older game archives that lend their space to mods (5 to 190 MB each, only when a mod needs one);
- **Riot's Data Dragon** for the portraits of the champions and the picture of skins that have none;
- **GitHub** to look for a new version of Magnolia (at its start and every 6 hours), and for the list of League patches
  with *Also search newer patches*;
- **Google Fonts** for the font of the window.

With *Champ Select* on, it also talks to the League client on your PC.

It never uploads your mods or anything about you.

## More

- [How League's WADs behave](docs/wad-findings.md): the findings, each with its proof
- [How it works](docs/how-it-works.md): what Magnolia does with them
- [Work of others](THIRD_PARTY.md) that Magnolia builds on
- [Contributing](CONTRIBUTING.md): report a mod that doesn't work, build, change the code
- [MIT license](LICENSE)

Magnolia isn't endorsed by Riot Games and doesn't reflect the views or opinions of Riot Games or anyone officially
involved in producing or managing Riot Games properties. Riot Games and League of Legends are trademarks of Riot Games,
Inc.
