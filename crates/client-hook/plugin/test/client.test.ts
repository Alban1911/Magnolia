import { expect, mock, test } from 'bun:test';
import { filterBinding, onEvents, onPlugin, onSelection } from '../src/client';

const g = globalThis as any;
const SELECTION = '/lol-champ-select/v1/session/my-selection';

test('only the champion select gets other data, and broken data is passed on', async () => {
  class Binding {
    observe(_: string, context: any, callback: any) { callback.call(context, [1]); }
  }
  // As in the client: a promise of a function that has `bindTo`.
  const libs: any = { getDataBinding: () => Promise.resolve(Object.assign(() => new Binding(), { bindTo: 1 })) };
  let extra: number | Error = 2;
  const replay = filterBinding(libs, {
    showSkins: (s: any) => { if (extra instanceof Error) throw extra; return [...s, extra]; },
    showInfo: (i) => i,
  } as any);
  const seen: string[] = [];
  const watch = async (plugin: string, path: string, what: string, context: any = {}) =>
    (await libs.getDataBinding(plugin))(path).observe(what, context, (d: any) => seen.push(d.join()));
  const gone = { isDestroyed: false };
  await watch('rcp-fe-lol-champ-select', '/lol-champ-select', '/v1/skin-carousel-skins');
  await watch('rcp-fe-lol-champ-select', '/lol-champ-select', '/v1/other');
  await watch('rcp-fe-lol-store', '/lol-champ-select', '/v1/skin-carousel-skins');
  await watch('rcp-fe-lol-champ-select', '/lol-champ-select', '/v1/skin-carousel-skins', gone);
  expect(seen.splice(0)).toEqual(['1,2', '1', '1', '1,2']);
  expect((await libs.getDataBinding('rcp-fe-lol-champ-select')).bindTo).toBe(1);
  gone.isDestroyed = true;
  extra = 3;
  replay();
  expect(seen.splice(0)).toEqual(['1,3']);
  extra = new Error('changed by Riot');
  replay();
  expect(seen).toEqual(['1']);
  expect(() => filterBinding({}, {} as any)()).not.toThrow();
});

test('what the player brings into the centre is heard of, and the client goes on', async () => {
  const views: number[] = [];
  const libs: any = { getDataBinding: async () => () => ({ observe() {} }) };
  filterBinding(libs, { showSkins: (s) => s, showInfo: (i) => i, view: (id) => { views.push(id); } });
  const set: any[] = [];
  let allowed = true;
  const carousel: any = { get: () => allowed, setSkin(skin: any) { set.push([this === carousel, skin]); } };
  const binding = (await libs.getDataBinding('rcp-fe-lol-champ-select'))('/lol-champ-select');
  // Both of them come from the same carousel.
  binding.observe('/v1/skin-selector-info', carousel, () => {});
  binding.observe('/v1/skin-carousel-skins', carousel, () => {});
  const skins = [{ id: 10901, unlocked: true }, { id: 10002, unlocked: false }, undefined];
  skins.forEach((skin) => carousel.setSkin(skin));
  allowed = false;
  carousel.setSkin(skins[0]);
  expect(views).toEqual([10901, 0, 0, 0]);
  expect(set).toEqual([...skins, skins[0]].map((skin) => [true, skin]));
});

test('only the requests that select a skin are changed', async () => {
  const sent: any[] = [];
  g.XMLHttpRequest = class { open() {} send(body: any) { sent.push(body); } };
  g.window = { fetch: async (_: any, init: any) => { sent.push(init?.body); } };
  onSelection((body) => { if (body === 'bad') throw new Error(); return `${body}!`; });
  const xhr = (method: string, url: string, body: any) => { const x = new g.XMLHttpRequest(); x.open(method, url); x.send(body); };
  xhr('PATCH', SELECTION, 'a');
  xhr('GET', SELECTION, 'b');
  xhr('PATCH', '/lol-champ-select/v1/session/actions/1', 'c');
  xhr('PATCH', SELECTION, 'bad');
  await g.window.fetch(SELECTION, { method: 'PATCH', body: 'd' });
  await g.window.fetch(SELECTION);
  expect(sent).toEqual(['a!', 'b', 'c', 'bad', 'd!', undefined]);
});

test('hears of the events it asked for, whatever else comes', () => {
  let receive: any;
  class Socket { static OPEN = 1; constructor(readonly url: string) {} addEventListener(_: string, f: any) { receive = f; } }
  g.window = { WebSocket: Socket };
  const heard: any[] = [];
  onEvents({ '/a': (d) => heard.push(d) });
  expect(new g.window.WebSocket('wss://x').url).toBe('wss://x');
  expect(g.window.WebSocket.OPEN).toBe(1);
  const event = (uri: string, eventType = 'Update') => receive({ data: JSON.stringify([8, 'OnJsonApiEvent', { uri, eventType, data: 5 }]) });
  event('/a');
  event('/ab');
  event('/a', 'Delete');
  for (const data of ['"/a"', 'x"/a"', '', null, new ArrayBuffer(1)]) receive({ data });
  expect(heard).toEqual([5, null]);
});

test('a plugin is seen before the others get it, and starts even if that fails', async () => {
  const dispatch = mock(() => true);
  g.document = { dispatchEvent: dispatch };
  const order: string[] = [];
  onPlugin({ libs: () => { order.push('us'); throw new Error(); } });
  const event: any = { type: 'riotPlugin.announce:libs', registrationHandler: (r: any) => r('provider') };
  expect(g.document.dispatchEvent(event)).toBe(true);
  expect(await event.registrationHandler(async () => 'api')).toBe('api');
  expect(order).toEqual(['us']);
  const other: any = { type: 'click' };
  g.document.dispatchEvent(other);
  expect(dispatch).toHaveBeenCalledTimes(2);
});
