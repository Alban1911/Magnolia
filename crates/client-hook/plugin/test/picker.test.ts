import { expect, test } from 'bun:test';
import { Picker } from '../src/picker';
import type { CustomSkin, Message, Reply, Session } from '../src/types';

const skins = [
  { id: 10000, isBase: true, unlocked: true },
  { id: 10007, unlocked: true, childSkins: [{ id: 10008, unlocked: true }] },
];
const custom = (n: number, injectsOn: number[]): CustomSkin =>
  ({ id: 10900 + n, modId: 'abc'[n], name: 'ABC'[n], bgUrl: null, tileUrl: null, injectsOn });

/** Magnolia and the client around a picker. `app` is what Magnolia knows. */
function stage({ gameId = 1, pick = null as Reply['pick'] } = {}) {
  const sent: Message[] = [];
  const logged: string[] = [];
  const app = { open: true, champion: 0, busy: false, ready: [] as string[], version: '1', pick, skins: [custom(0, [0]), custom(1, [7])], refuse: '' };
  const picker = new Picker({
    async ask(message) {
      await tick();
      if (!app.open) return null;
      if (message.event === 'status') return { ok: true, version: app.version, busy: app.busy, ready: app.ready, pick: app.pick };
      if (message.event === 'champion') {
        app.champion = message.championId;
        return { ok: true };
      }
      sent.push(message);
      if (app.refuse && message.event === 'select') return { ok: false, error: app.refuse };
      app.pick = message.event === 'select' ? { modId: message.modId, gameId: message.gameId } : null;
      return { ok: true };
    },
    index: async () => ({ 10: app.skins, 99: [] }),
    replay() {},
    log: (problem) => { logged.push(problem); },
    wait: () => new Promise((done) => setTimeout(done, 2)),
  });
  const session = (more: Partial<Session> = {}, championId = 10): Session =>
    ({ gameId, localPlayerCellId: 1, myTeam: [{ cellId: 1, championId }], timer: { phase: 'PLANNING' }, ...more });
  /** The player clicks a skin: what the client sends, and that it then has that one selected. */
  const click = (selectedSkinId: number) => {
    const body = picker.translate(JSON.stringify({ selectedSkinId, spell1Id: 4 }));
    const official = JSON.parse(body).selectedSkinId;
    picker.showInfo({ selectedSkinId: official });
    return official;
  };
  const shown = (official: number) => picker.showInfo({ selectedSkinId: official }).selectedSkinId;
  const names = () => sent.map((m) => (m.event === 'select' ? m.modId : m.event));
  /** Long enough for everything to be over, in steps: a slow computer makes each of them longer, not fewer. */
  const settle = async () => { for (let i = 0; i < 12; i++) await new Promise((done) => setTimeout(done, 2)); };
  return { app, picker, sent, logged, session, click, shown, names, settle };
}
const tick = () => new Promise((done) => setTimeout(done));

async function started(options = {}) {
  const s = stage(options);
  s.picker.showSkins(skins);
  s.picker.onSession(s.session());
  await s.settle();
  s.sent.length = 0;
  return s;
}

test('official skins and chromas always reach Riot as they were picked', async () => {
  const s = await started();
  for (const id of [10007, 10008, 10000]) expect(s.click(id)).toBe(id);
  const spells = '{"spell1Id":4}';
  expect(s.picker.translate(spells)).toBe(spells);
  expect(s.picker.translate('no json')).toBe('no json');
  await s.settle();
  expect(s.names()).toEqual([]);
  s.picker.onSession(null);
});

test('a custom skin is selected as the official one it shows on, and stays picked', async () => {
  const s = await started();
  expect(s.click(10901)).toBe(10007);
  await s.settle();
  expect(s.names()).toEqual(['b']);
  expect(s.sent[0]).toMatchObject({ championId: 10, gameId: 1 });
  expect(s.shown(10007)).toBe(10901);
  expect(s.logged).toEqual([]);
  // The match starts: the pick is for it.
  s.picker.onSession(null);
  s.picker.onPhase('InProgress');
  await s.settle();
  expect(s.names()).toEqual(['b']);
  expect(s.app.pick?.modId).toBe('b');
});

test('the last of two quick picks wins', async () => {
  const s = await started();
  s.app.busy = true;
  s.click(10900);
  await tick();
  s.click(10901);
  await s.settle();
  s.app.busy = false;
  await s.settle();
  expect(s.names()).toEqual(['a', 'b']);
  expect(s.shown(10007)).toBe(10901);
  s.picker.onSession(null);
});

test('an official skin takes the custom one out', async () => {
  const s = await started();
  s.click(10900);
  await s.settle();
  expect(s.click(10007)).toBe(10007);
  await s.settle();
  expect(s.names()).toEqual(['a', 'clear']);
  expect(s.shown(10007)).toBe(10007);
  s.picker.onSession(null);
});

test('a skin that stays in the centre is installed before the client selects it', async () => {
  const s = await started();
  void s.picker.view(10900);
  void s.picker.view(10901); // only passed by the first
  await s.settle();
  expect(s.names()).toEqual(['b']);
  // The client does not show it as selected before it is.
  expect(s.click(10901)).toBe(10007);
  await s.settle();
  expect(s.names()).toEqual(['b']);
  expect(s.shown(10007)).toBe(10901);
  // One that can't be selected changes nothing, an official one takes it out.
  void s.picker.view(0);
  await s.settle();
  expect(s.names()).toEqual(['b']);
  void s.picker.view(10007);
  await s.settle();
  expect(s.names()).toEqual(['b', 'clear']);
  s.picker.onSession(s.session({ timer: { phase: 'GAME_STARTING' } }));
  void s.picker.view(10900);
  await s.settle();
  expect(s.names()).toEqual(['b', 'clear']);
  s.picker.onSession(null);
});

test('Magnolia knows the champion, also once it is opened again', async () => {
  const s = stage();
  const intent = { myTeam: [{ cellId: 1, championId: 0, championPickIntent: 10 }] };
  s.picker.onSession(s.session(intent));
  await s.settle();
  expect(s.app.champion).toBe(10);
  s.picker.onSession(s.session({}, 99));
  await s.settle();
  expect(s.app.champion).toBe(99);
  s.app.open = false;
  s.app.champion = 0;
  await s.settle();
  s.app.open = true;
  await s.settle();
  expect(s.app.champion).toBe(99);
  s.picker.onSession(null);
  await s.settle();
  expect(s.app.champion).toBe(0);
});

test('champion select that ends during the installation takes nothing out', async () => {
  const s = await started();
  s.app.busy = true;
  s.click(10900);
  await tick();
  s.picker.onSession(null);
  s.app.busy = false;
  await s.settle();
  expect(s.names()).toEqual(['a']);
});

test('a skin that could not be installed is not shown as picked', async () => {
  const s = await started();
  s.app.busy = true;
  s.click(10900);
  await s.settle();
  s.app.pick = null; // as a failed sync leaves it
  s.app.busy = false;
  await s.settle();
  expect(s.logged.at(-1)).toContain('could not be installed');
  expect(s.shown(10000)).toBe(10000);
  s.app.refuse = 'A match is running.';
  s.click(10900);
  await s.settle();
  expect(s.logged.at(-1)).toBe('A match is running.');
  expect(s.shown(10000)).toBe(10000);
  s.picker.onSession(null);
});

test('a pick of an earlier game is over, one of this game goes on after a reload', async () => {
  const old = stage({ gameId: 2, pick: { modId: 'a', gameId: 1 } });
  old.picker.showSkins(skins);
  old.picker.onSession(old.session());
  await old.settle();
  expect(old.names()).toEqual(['clear']);

  const same = stage({ gameId: 2, pick: { modId: 'a', gameId: 2 } });
  same.picker.showSkins(skins);
  same.picker.onSession(same.session());
  await same.settle();
  expect(same.names()).toEqual([]);
  expect(same.shown(10000)).toBe(10900);

  // Practice games have no number.
  const practice = stage({ gameId: 0, pick: { modId: 'a', gameId: 0 } });
  practice.picker.onSession(practice.session());
  await practice.settle();
  expect(practice.names()).toEqual(['clear']);
  for (const s of [old, same, practice]) s.picker.onSession(null);
});

test('a dodge, a lobby and another champion clear the pick', async () => {
  const s = await started();
  s.click(10900);
  await s.settle();
  s.picker.onSession(s.session({}, 99));
  await s.settle();
  expect(s.names()).toEqual(['a', 'clear']);
  s.picker.onSession(s.session());
  s.click(10900);
  await s.settle();
  s.picker.onSession(null);
  s.picker.onPhase('Lobby');
  await s.settle();
  expect(s.names()).toEqual(['a', 'clear', 'a', 'clear']);
});

test('too late: what is selected stays, the official skin still changes', async () => {
  const s = await started();
  s.click(10900);
  await s.settle();
  s.picker.onSession(s.session({ timer: { phase: 'GAME_STARTING' } }));
  expect(s.click(10901)).toBe(10000);
  expect(s.click(10007)).toBe(10007);
  await s.settle();
  expect(s.names()).toEqual(['a']);
  expect(s.shown(10007)).toBe(10007); // `a` only shows on the base skin
  expect(s.shown(10000)).toBe(10900);
  s.picker.onSession(null);
});

test('close to the end, only what takes less than a second is changed', async () => {
  const s = await started();
  const left = (ms: number) => s.picker.onSession(s.session({
    timer: { phase: 'FINALIZATION', adjustedTimeLeftInPhase: ms, totalTimeInPhase: 10_000, internalNowInEpochMs: Date.now() },
  }));
  s.app.ready = ['a'];
  await s.settle();
  left(3_500);
  // Not ready. Then one that is, and back to the base skin.
  s.click(10901);
  await s.settle();
  expect(s.names()).toEqual([]);
  s.click(10900);
  await s.settle();
  expect(s.shown(10000)).toBe(10900);
  s.click(10000);
  await s.settle();
  expect(s.names()).toEqual(['a', 'clear']);
  expect(s.shown(10000)).toBe(10000);

  // Magnolia is still at something that takes long: it would not get to it.
  s.click(10900);
  await s.settle();
  s.app.busy = true;
  await s.settle();
  left(3_500);
  s.click(10000);
  await s.settle();
  expect(s.names()).toEqual(['a', 'clear', 'a']);
  expect(s.shown(10000)).toBe(10900);
  s.picker.onSession(null);
});

test('a skin that stayed in the centre in time is selected, also when the client asks late', async () => {
  const s = await started();
  s.app.ready = ['b'];
  await s.settle();
  await s.picker.view(10901);
  s.picker.onSession(s.session({ timer: { phase: 'GAME_STARTING' } }));
  expect(s.click(10901)).toBe(10007);
  await s.settle();
  expect(s.names()).toEqual(['b']);
  s.picker.onSession(null);
});

test('without Magnolia the client is as it was', async () => {
  const s = await started();
  expect(s.picker.showSkins(skins)).toHaveLength(4);
  s.app.open = false;
  await s.settle();
  expect(s.picker.showSkins(skins)).toBe(skins);
  // It comes back.
  s.app.open = true;
  await s.settle();
  expect(s.picker.showSkins(skins)).toHaveLength(4);
  // A skin turned off there is no longer picked.
  s.click(10900);
  await s.settle();
  s.app.skins = [custom(1, [7])];
  s.app.version = '2';
  await s.settle();
  expect(s.shown(10000)).toBe(10000);
  expect(s.names().at(-1)).toBe('clear');
  s.picker.onSession(null);
});
