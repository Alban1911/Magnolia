/** A custom skin Magnolia offers (`src/ui/carousel/index.rs`). */
export interface CustomSkin {
  /** Its number in the carousel, never sent to Riot. */
  id: number;
  modId: string;
  name: string;
  /** Pictures made for it. `null`: those of the official skin below it. */
  bgUrl: string | null;
  tileUrl: string | null;
  /** The official skins it shows on. None: not known, so whichever is selected. */
  injectsOn: number[];
}

/** The custom skins by champion id. */
export type SkinIndex = Record<string, CustomSkin[]>;

/** A skin as the client's carousel has it. Only what is read or changed here. */
export interface ClientSkin {
  id: number;
  isBase?: boolean;
  unlocked?: boolean;
  ownership?: Record<string, unknown>;
  childSkins?: ClientSkin[];
  [key: string]: unknown;
}

/** `/lol-champ-select/v1/skin-selector-info` */
export interface SelectorInfo {
  selectedSkinId?: number;
  [key: string]: unknown;
}

export interface Timer {
  phase?: string;
  adjustedTimeLeftInPhase?: number;
  totalTimeInPhase?: number;
  internalNowInEpochMs?: number;
  isInfinite?: boolean;
}

/** `/lol-champ-select/v1/session` */
export interface Session {
  gameId?: number;
  localPlayerCellId?: number;
  myTeam?: { cellId?: number; championId?: number; championPickIntent?: number; selectedSkinId?: number }[];
  timer?: Timer;
}

/** What Magnolia is told (`src/ui/carousel/events.rs`). */
export type Message =
  | { event: 'select'; modId: string; championId: number; gameId: number }
  | { event: 'clear' }
  /** The champion the player has or looks at, 0 for none: its skins are made ready. */
  | { event: 'champion'; championId: number }
  | { event: 'status' };

/** What it answers. */
export interface Reply {
  ok: boolean;
  /** Why not, in words for the player. */
  error?: string;
  /** Changes with the skins it offers. */
  version?: string;
  /** Mods are being written. */
  busy?: boolean;
  /** The mods that only have to be written: it takes less than a second. */
  ready?: string[];
  /** The custom skin that is chosen, and in which game. */
  pick?: { modId: string; gameId: number } | null;
}
