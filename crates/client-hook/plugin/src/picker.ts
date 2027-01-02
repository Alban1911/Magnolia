/**
 * The custom skin the player picks in champion select.
 *
 * The client never learns that it is not a skin of Riot's: a request that selects one goes out with the official
 * skin it shows on, and the client is told that the custom one is selected. Requests for official skins are
 * never held back or changed.
 */
import { isCustom, me, officialFor, owned, tooLate, withCustoms } from './skins';
import type { ClientSkin, CustomSkin, Message, Reply, SelectorInfo, Session, SkinIndex } from './types';

const LOOK_EVERY_MS = 1000;
const FOLLOW_EVERY_MS = 400;
/** A skin that is in the centre for this long is meant. The client itself waits for half a second. */
const MEANT_AFTER_MS = 120;
/** No match can start from these without another champion select. */
const OVER = ['None', 'Lobby', 'Matchmaking', 'ReadyCheck'];

/** What the picker needs of the world around it. */
export interface World {
  ask(message: Message): Promise<Reply | null>;
  index(): Promise<SkinIndex>;
  /** Show the carousel again, after something changed here. */
  replay(): void;
  /** For the log of the client. The player sees that the official skin is selected again, and Magnolia says why. */
  log(problem: string): void;
  wait(ms: number): Promise<void>;
}

export class Picker {
  private index: SkinIndex = {};
  private version: string | undefined;
  private session: Session | null = null;
  private champion = 0;
  private selected = 0;
  private skins: ClientSkin[] = [];
  /** What the player chose, `null` for no custom skin. `undefined`: nothing, what Magnolia has stays. */
  private wanted: CustomSkin | null | undefined;
  /** The mod Magnolia was last told to use, `null` for none. `undefined`: not known. */
  private told: string | null | undefined;
  /** What Magnolia still has from before this champion select was not looked at yet. */
  private isNew = false;
  private telling = false;
  /** The mods that are written at once. */
  private ready = new Set<string>();
  /** What Magnolia is at takes long: the next change waits for it. */
  private slow = false;
  /** The champion Magnolia makes the skins of ready. */
  private preparing = 0;
  /** Counts what the player brings into the centre. */
  private views = 0;
  private looking = false;

  constructor(private readonly world: World) {}

  // --- What the client shows -----------------------------------------------------------------------------

  showSkins(skins: ClientSkin[]): ClientSkin[] {
    if (!Array.isArray(skins)) return skins;
    this.skins = skins;
    return withCustoms(skins, this.champion, this.customs());
  }

  showInfo(info: SelectorInfo): SelectorInfo {
    if (!info || typeof info !== 'object') return info;
    this.selected = info.selectedSkinId ?? 0;
    return this.wanted && this.isSeen(this.wanted) ? { ...info, selectedSkinId: this.wanted.id } : info;
  }

  // --- What the client does ------------------------------------------------------------------------------

  /**
   * The player brought the skin `id` into the centre of the carousel. The client selects it a little later; what it
   * takes in the game starts now. `id` 0: one that can't be selected, and the last one still will be.
   */
  async view(id: number): Promise<void> {
    if (!id) return;
    const view = ++this.views;
    await this.world.wait(MEANT_AFTER_MS);
    if (view !== this.views || !this.session) return;
    const custom = isCustom(id) ? this.pickable(id)?.custom : null;
    if (custom === undefined || (!custom && !this.wanted) || this.isLate(custom)) return;
    this.wanted = custom;
    void this.tell();
  }

  /** The body to send in place of `body`, which selects a skin (or spells, in the same request). */
  translate(body: string): string {
    let asked: { selectedSkinId?: unknown } | null;
    try {
      asked = JSON.parse(body);
    } catch {
      return body;
    }
    const id = asked?.selectedSkinId;
    if (typeof id !== 'number' || id <= 0) return body;
    if (!isCustom(id)) {
      if (this.wanted) setTimeout(() => this.choose(null));
      return body;
    }
    let pick = this.pickable(id);
    // One that stayed in the centre is on its way already.
    if (pick && !this.stillWants(pick.custom) && this.isLate(pick.custom)) pick = undefined;
    // Too late, or no longer offered: what is selected stays.
    setTimeout(() => (pick ? this.choose(pick.custom) : this.world.replay()));
    return JSON.stringify({ ...asked, selectedSkinId: pick?.official || this.selected || this.champion * 1000 });
  }

  /** The client is somewhere else (`/lol-gameflow/v1/gameflow-phase`). */
  onPhase(phase: string): void {
    if (!OVER.includes(phase)) return;
    this.onSession(null);
    this.forget();
  }

  /** `next`: the champion select as it is now, `null` once it is over. */
  onSession(next: Session | null): void {
    const before = this.session;
    this.session = next;
    if (!next) {
      // A match may start now: what was picked stays in the game.
      this.champion = 0;
      this.wanted = undefined;
      this.prepare();
      return;
    }
    const isNew = !before || (!!next.gameId && !!before.gameId && next.gameId !== before.gameId);
    const champion = me(next)?.championId ?? 0;
    if (isNew) {
      this.isNew = true;
      this.wanted = undefined;
      this.told = undefined;
    }
    if (champion !== this.champion) {
      this.champion = champion;
      if (this.wanted) this.forget();
      this.world.replay();
    }
    this.prepare();
    void this.look();
  }

  // --- What Magnolia is told -----------------------------------------------------------------------------

  /** Use `custom`, or none. */
  choose(custom: CustomSkin | null): void {
    if (!this.stillWants(custom) && this.isLate(custom)) {
      this.world.replay();
      return;
    }
    this.wanted = custom;
    this.world.replay();
    void this.tell();
  }

  /** Tell Magnolia whose skins may be picked next. */
  private prepare(): void {
    const player = me(this.session);
    const championId = player?.championId || player?.championPickIntent || 0;
    if (championId === this.preparing) return;
    this.preparing = championId;
    void this.world.ask({ event: 'champion', championId });
  }

  /** Whatever was picked before is not for this champion select. */
  private forget(): void {
    this.wanted = null;
    this.told = undefined;
    void this.tell();
  }

  /** Tell Magnolia what is wanted, until it knows. What is chosen meanwhile follows. */
  private async tell(): Promise<void> {
    if (this.telling) return;
    this.telling = true;
    try {
      while (this.wanted !== undefined && this.told !== (this.wanted?.modId ?? null)) {
        const custom = this.wanted;
        this.slow ||= !!custom && !this.ready.has(custom.modId);
        const reply = await this.world.ask(
          custom
            ? { event: 'select', modId: custom.modId, championId: this.champion, gameId: this.session?.gameId ?? 0 }
            : { event: 'clear' },
        );
        this.told = reply?.ok ? (custom?.modId ?? null) : undefined;
        if (!this.stillWants(custom)) continue;
        if (!custom) {
          // Not done: once more with the next look, or at the next champion select.
          if (!reply?.ok) return;
          continue;
        }
        const problem = reply?.ok ? await this.follow(custom) : (reply?.error ?? 'Magnolia does not answer.');
        if (!this.stillWants(custom)) continue;
        if (problem) {
          // It may still be on its way in: it is taken back next.
          this.wanted = null;
          this.told = undefined;
          this.world.replay();
          this.world.log(problem);
        }
      }
    } finally {
      this.telling = false;
      this.slow = false;
    }
  }

  /** Wait until `custom` is in the game. What went wrong, if it did. */
  private async follow(custom: CustomSkin): Promise<string | undefined> {
    while (this.stillWants(custom)) {
      const now = await this.world.ask({ event: 'status' });
      if (!now) return 'Magnolia was closed.';
      if (!now.busy) {
        return now.pick?.modId === custom.modId ? undefined : `${custom.name} could not be installed. Magnolia says why.`;
      }
      await this.world.wait(FOLLOW_EVERY_MS);
    }
    return undefined;
  }

  /** While champion select lasts: follow what Magnolia offers. */
  private async look(): Promise<void> {
    if (this.looking) return;
    this.looking = true;
    try {
      while (this.session) {
        const now = await this.world.ask({ event: 'status' });
        if (now) this.prepare();
        else this.preparing = 0;
        this.ready = new Set(now?.ready);
        if (now?.version !== this.version) await this.load(now?.version);
        if (this.isNew) {
          this.isNew = false;
          this.takeOver(now?.pick);
        } else if (now && !this.telling) {
          // Turned off in Magnolia.
          if (this.wanted && !now.busy && now.pick?.modId !== this.wanted.modId) {
            this.wanted = null;
            this.told = null;
            this.world.replay();
          }
          void this.tell();
        }
        if (!this.telling) this.slow = !!now?.busy;
        await this.world.wait(LOOK_EVERY_MS);
      }
    } finally {
      this.looking = false;
    }
  }

  /** Go on with a pick of this very game, after the client was loaded again. Any other is over. */
  private takeOver(pick: Reply['pick']): void {
    // The player was faster.
    if (this.wanted !== undefined) return;
    const same = pick && pick.gameId !== 0 && pick.gameId === this.session?.gameId;
    const custom = same ? this.customs().find((c) => c.modId === pick.modId) : undefined;
    if (!custom) {
      this.forget();
      return;
    }
    this.wanted = custom;
    this.told = custom.modId;
    this.world.replay();
  }

  /** Get the skins Magnolia offers as `version`. `undefined`: it is not there. */
  private async load(version: string | undefined): Promise<void> {
    this.index = version === undefined ? {} : await this.world.index();
    this.version = version;
    // The numbers may have changed.
    const wanted = this.wanted;
    if (wanted) this.wanted = this.customs().find((c) => c.modId === wanted.modId) ?? null;
    this.world.replay();
  }

  // ---------------------------------------------------------------------------------------------------------

  /** Compared by mod: the skins are read again when Magnolia offers others. */
  private stillWants(custom: CustomSkin | null): boolean {
    return this.wanted !== undefined && this.wanted?.modId === custom?.modId;
  }

  private customs(): CustomSkin[] {
    return this.index[this.champion] ?? [];
  }

  /** The custom skin `id`, and the official one to select for it. */
  private pickable(id: number): { custom: CustomSkin; official: number } | undefined {
    const custom = this.customs().find((c) => c.id === id);
    const official = custom && officialFor(custom.injectsOn, this.champion, this.selected, owned(this.skins));
    return custom && official ? { custom, official } : undefined;
  }

  /** Whether it is too late to have `next` in the game, or none. */
  private isLate(next: CustomSkin | null): boolean {
    return tooLate(this.session?.timer, !this.slow && (!next || this.ready.has(next.modId)));
  }

  /** In the last seconds another official skin can still be selected, but not the mod changed with it. */
  private isSeen(custom: CustomSkin): boolean {
    return !this.isLate(null) || officialFor(custom.injectsOn, this.champion, this.selected, new Set()) !== 0;
  }
}
