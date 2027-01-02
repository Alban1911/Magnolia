import { expect, test } from 'bun:test';
import { isCustom, officialFor, owned, tooLate, withCustoms } from '../src/skins';
import type { CustomSkin } from '../src/types';

const custom = (id: number, injectsOn: number[], art = false): CustomSkin => ({
  id, injectsOn, modId: `mod-${id}`, name: `Custom ${id}`, bgUrl: art ? 'bg' : null, tileUrl: art ? 'tile' : null,
});
const kayle = [
  { id: 10000, isBase: true, unlocked: true, name: 'Kayle', splashPath: 'base', tilePath: 't', childSkins: [] },
  { id: 10005, unlocked: false, name: 'Locked', splashPath: 'locked' },
  { id: 10007, unlocked: true, name: 'Owned', splashPath: 'owned', childSkins: [{ id: 10008, unlocked: true }, { id: 10009 }] },
];

test('a custom skin goes on an official one the player has', () => {
  const has = owned(kayle);
  expect([...has]).toEqual([10000, 10007, 10008]);
  expect(officialFor([0, 7], 10, 10007, has)).toBe(10007); // what is selected stays
  expect(officialFor([5, 7], 10, 10000, has)).toBe(10007); // 5 is locked
  expect(officialFor([8], 10, 10000, has)).toBe(10008);
  expect(officialFor([5, 9], 10, 10000, has)).toBe(0);
  expect(officialFor([0], 10, 99007, has)).toBe(10000); // still that of the champion before
  expect(officialFor([], 10, 10008, has)).toBe(10008); // not known: any
  expect(officialFor([], 10, 99007, has)).toBe(10000);
});

test('the first custom skin of every champion is one', () => {
  for (const champion of [1, 10, 40, 50, 99, 350, 950]) {
    expect(isCustom(champion * 1000)).toBe(false);
    expect(isCustom(champion * 1000 + 99)).toBe(false);
    expect(isCustom(champion * 1000 + 900)).toBe(true);
  }
});

test('the carousel has the custom skins after the base skin, and stays itself as it was', () => {
  const before = JSON.stringify(kayle);
  const out = withCustoms(kayle, 10, [custom(10900, [0], true), custom(10901, [7]), custom(10902, [5])]);
  expect(JSON.stringify(kayle)).toBe(before);
  expect(out.map((s) => s.id)).toEqual([10000, 10900, 10901, 10005, 10007]);
  expect(out[1]).toMatchObject({ splashPath: 'bg', tilePath: 'tile', isBase: false, unlocked: true });
  expect(out[1]).not.toHaveProperty('squarePortraitPath'); // only fields the client has
  expect(out[2]).toMatchObject({ splashPath: 'owned', childSkins: [] });
  expect(withCustoms(kayle, 99, [custom(99900, [0])])).toBe(kayle); // those of the champion before
});

test('nothing is changed in the last seconds', () => {
  const at = (left: number, total: number, more = {}, quick = false) =>
    tooLate({ phase: 'FINALIZATION', adjustedTimeLeftInPhase: left, totalTimeInPhase: total, internalNowInEpochMs: 1000, ...more }, quick, 1000);
  expect(at(10_001, 30_000)).toBe(false);
  expect(at(9_999, 30_000)).toBe(true);
  expect(at(4_100, 10_000)).toBe(false);
  expect(at(3_900, 10_000)).toBe(true);
  expect(at(0, 30_000, { isInfinite: true })).toBe(false);
  // What takes less than a second.
  expect(at(2_100, 30_000, {}, true)).toBe(false);
  expect(at(1_900, 30_000, {}, true)).toBe(true);
  expect(at(2_100, 10_000, {}, true)).toBe(false);
  expect(tooLate({ phase: 'FINALIZATION', adjustedTimeLeftInPhase: 30_000, totalTimeInPhase: 30_000, internalNowInEpochMs: 1 }, false, 21_000)).toBe(true);
  expect(tooLate({ phase: 'BAN_PICK', adjustedTimeLeftInPhase: 1 })).toBe(false);
  expect(tooLate({ phase: 'GAME_STARTING' })).toBe(true);
  expect(tooLate(undefined)).toBe(false);
});
