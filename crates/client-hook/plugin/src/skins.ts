/**
 * Which official skin a custom one shows on, and the carousel with the custom skins in it.
 *
 * `owned`, `officialFor`, `tooLate` and the idea of `withCustoms` are adapted from SkinLabs by Miyzuu
 * (https://github.com/Miyzuu/SkinLabs-Hide-Locked-and-Show-Custom-Skins, MIT).
 */
import type { ClientSkin, CustomSkin, Session, Timer } from './types';

/** The custom skins of a champion are numbered from here; the official ones stay far below. */
const FIRST_CUSTOM = 900;
/** Nothing that takes long is changed this close to the end of champion select, or in this last part of a short final phase. */
const LAST_CALL_MS = 10_000;
const LAST_CALL_PART = 0.4;
/** The same for what takes less than a second. */
const QUICK_LAST_CALL_MS = 2_000;

export const isCustom = (id: number): boolean => id % 1000 >= FIRST_CUSTOM;
export const championOf = (id: number): number => Math.floor(id / 1000);

export const me = (session: Session | null) =>
  session?.myTeam?.find((p) => p.cellId === session.localPlayerCellId);

/** Whether mods could no longer be written before the match starts. `quick`: they take less than a second. */
export function tooLate(timer: Timer | undefined, quick = false, now = Date.now()): boolean {
  if (timer?.phase === 'GAME_STARTING') return true;
  if (timer?.phase !== 'FINALIZATION' || timer.isInfinite) return false;
  const passed = timer.internalNowInEpochMs ? now - timer.internalNowInEpochMs : 0;
  const left = (timer.adjustedTimeLeftInPhase ?? 0) - passed;
  const last = Math.min(LAST_CALL_MS, (timer.totalTimeInPhase ?? Infinity) * LAST_CALL_PART);
  return left < (quick ? Math.min(last, QUICK_LAST_CALL_MS) : last);
}

/** The official skins the player can select, chromas included. */
export function owned(skins: ClientSkin[]): Set<number> {
  const ids = new Set<number>();
  for (const skin of skins) {
    if (skin.unlocked || skin.isBase) ids.add(skin.id);
    for (const chroma of skin.childSkins ?? []) if (chroma.unlocked) ids.add(chroma.id);
  }
  return ids;
}

/**
 * The official skin to select for a custom one that shows on `injectsOn`: the selected one when it does, else
 * the first the player has. 0: none.
 */
export function officialFor(injectsOn: number[], champion: number, selected: number, has: Set<number>): number {
  const ours = championOf(selected) === champion;
  if (!injectsOn.length) return ours ? selected : champion * 1000;
  if (ours && injectsOn.includes(selected % 1000)) return selected;
  const sorted = [...injectsOn].sort((a, b) => a - b).map((n) => champion * 1000 + n);
  return sorted.find((id) => has.has(id)) ?? 0;
}

const BACKGROUNDS = [
  'splashPath', 'uncenteredSplashPath', 'centeredSplashPath', 'loadScreenPath', 'loadscreenPath', 'groupSplash',
];
const VIDEOS = ['splashVideoPath', 'collectionSplashVideoPath'];
const TILES = ['tilePath', 'cardSplashPath', 'iconPath', 'squarePortraitPath'];

/** `custom` as a skin of the client, made from the official skin `like` that it shows on. */
function asClientSkin(custom: CustomSkin, like: ClientSkin): ClientSkin {
  const skin: ClientSkin = {
    ...like,
    id: custom.id,
    name: custom.name,
    isBase: false,
    unlocked: true,
    disabled: false,
    isChampionUnlocked: true,
    stillObtainable: false,
    ownership: {
      ...like.ownership, owned: true, loyaltyReward: false, xboxGPReward: false, rental: { rented: false },
    },
    childSkins: [],
    emblems: [],
    chromaPreviewPath: null,
  };
  const put = (keys: string[], value: unknown) => keys.forEach((key) => { if (key in like) skin[key] = value; });
  if (custom.bgUrl) {
    put(BACKGROUNDS, custom.bgUrl);
    put(VIDEOS, null);
  }
  if (custom.tileUrl) put(TILES, custom.tileUrl);
  return skin;
}

/**
 * The client's `skins` with the `customs` of `champion` after the base skin. Those that only show on official
 * skins the player does not have are left out. `skins` itself stays as it is.
 */
export function withCustoms(skins: ClientSkin[], champion: number, customs: CustomSkin[]): ClientSkin[] {
  // The skins of the champion before, for a moment.
  if (!skins.length || !customs.length || championOf(skins[0].id) !== champion) return skins;
  const has = owned(skins);
  const base = skins.find((s) => s.isBase) ?? skins[0];
  const made = customs.flatMap((custom) => {
    const id = officialFor(custom.injectsOn, champion, base.id, has);
    if (!id) return [];
    const like = skins.find((s) => s.id === id || s.childSkins?.some((c) => c.id === id)) ?? base;
    return [asClientSkin(custom, like)];
  });
  const at = skins.indexOf(base) + 1;
  return [...skins.slice(0, at), ...made, ...skins.slice(at)];
}
