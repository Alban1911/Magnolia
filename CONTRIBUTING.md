# Contributing

## Report a problem

Open an issue with:

- the mod: its name, version and where to get it (don't attach mods that aren't yours);
- the log: **Settings > Log > Show file** (your Windows user name is not in it);
- the message Magnolia shows;
- the other mods that were on, your client language, and the game mode if it happened in a match;
- what you see in the game, with a screenshot if you can.

Try the mod alone first: that tells a broken mod from two that clash.

## Build

You need Windows 10 or 11 and [Rust](https://rustup.rs) 1.88 or newer, with the Visual Studio C++ build tools.

```powershell
cargo build --release --workspace   # target\release\magnolia.exe and magnolia_client.dll
cargo test --workspace
```

The part that runs in the League client is TypeScript (`crates/client-hook/plugin`). Its built form, `dist/carousel.js`, is in
the repository and goes into the DLL, so you only need [bun](https://bun.sh) to change it:

```powershell
cd crates\client-hook\plugin
bun run build; bun run typecheck; bun test   # the tests also check that dist is current
```

Rust writes the folders of your PC into the exe. To publish one without your user name in it:

```powershell
$env:CARGO_ENCODED_RUSTFLAGS = @(
    "--remap-path-prefix=$HOME\.cargo\registry\src=crates"
    "--remap-path-prefix=$HOME\.rustup=rustup"
    "--remap-path-prefix=$PWD=magnolia"
    "-Clink-arg=/PDBALTPATH:magnolia.pdb"
) -join [char]0x1f
cargo build --release --workspace
```

The installer is made from that exe and DLL with [Inno Setup 6](https://jrsoftware.org/isinfo.php), and takes its version from it:

```powershell
& "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe" installer.iss   # target\installer\Magnolia_Setup_x.y.z.exe
```

Magnolia updates itself from the latest release on GitHub. For that, the tag is the version (`x.y.z`), the setup is
attached under the name above, and the exe, `magnolia_client.dll` and
the setup are signed with a certificate of the same name as before. A signed Magnolia refuses a DLL somebody else signed.

## The code

| Folder | What it does |
| --- | --- |
| `src/formats` | file formats: WAD, BIN, textures, sound banks, manifests, mod archives |
| `src/game` | the installed game: an index of its files, and which archives it loads together |
| `src/catalog` | the containers, and checking them against the game |
| `src/packing` | making data fit a slot exactly |
| `src/planning` | deciding where every file of the mods goes |
| `src/apply` | writing it, and restoring the stock files |
| `src/ui` | the library, the server behind the window, and its page (`page/`) |
| `src/ui/carousel` | the custom skins in champion select, on the side of Magnolia |
| `crates/client-hook` | the same in the League client: the DLL, and its script (`plugin/`) |

[How League's WADs behave](docs/wad-findings.md) and [How it works](docs/how-it-works.md) explain the ideas; each module starts with a comment on its own part.

## Rules

- **Never change a TOC,** and never write to a WAD other than through a slot.
- **All or nothing.** A mod that can't be installed completely is refused with a reason, before any game file is touched.
  Nothing is left out without telling the user.
- **No special cases.** Rules follow from the data of the game and the mod, never from the name of a mod, champion or
  patch.
- **Everything can be undone.** Back up and record a change before making it.
- When the bytes written for the same plan change, raise `APPLIER_VERSION` (`src/apply/state/directives.rs`), so that
  installed mods are applied again. The other `*_VERSION` constants do the same for cached results.
- No game files, mods or other copyrighted content in the repository. Tests make up their own data.

## Test

`cargo test` needs neither League nor the network. Some tests read an installed game and only run when asked:

```powershell
cargo test --release -- --ignored --nocapture
```

They look in `C:\Riot Games\League of Legends\Game`, or in `MAGNOLIA_GAME_DIR`. A few need more data and name the variable
to set.

Two tools try real mods. They don't write to the game unless told to, and never to one under `Riot Games`:

```powershell
cargo run --release --example corpus -- <game folder> <state folder> <list.txt>    # each mod alone
cargo run --release --example stack_check -- <game folder> <state folder> <ids>    # mods together
```

To test installing for real, use a **copy** of the `Game` folder and a separate state folder, and compare every file with
the original after restoring. Then play a match: only the game shows whether a mod really works.

## Pull requests

- One change per pull request: what was wrong, what is different now, how you tested it.
- A test for every fix.
- `cargo fmt`, `cargo clippy --all-targets` without new warnings, and `cargo test` pass.
- Update the README and `docs` when behaviour changes.
- A new finding in [`docs/wad-findings.md`](docs/wad-findings.md) needs its proof: a measurement others can repeat, or a test
  in the game with the date, the patch, the one thing you changed and what the log said.

Contributions are under the [MIT license](LICENSE).
