/**
 * The places where the League client is listened to: its plugins as they start, the data its carousel gets, the
 * requests it sends and the events it receives.
 *
 * `filterBinding` is adapted from SkinLabs by Miyzuu
 * (https://github.com/Miyzuu/SkinLabs-Hide-Locked-and-Show-Custom-Skins, MIT).
 *
 * Whatever goes wrong here, the client gets what it would have had without Magnolia.
 */
import { log } from './bridge';
import type { ClientSkin, SelectorInfo } from './types';

const ANNOUNCE = 'riotPlugin.announce:';
export const CHAMP_SELECT_PLUGIN = 'rcp-fe-lol-champ-select';
const CHAMP_SELECT = '/lol-champ-select';
export const SESSION = `${CHAMP_SELECT}/v1/session`;
export const PHASE = '/lol-gameflow/v1/gameflow-phase';
const SELECTION = `${SESSION}/my-selection`;

/* eslint-disable @typescript-eslint/no-explicit-any */

/** `change(value)`, or `value` when that fails. */
function safely<T>(change: (value: T) => T, value: T): T {
  try {
    return change(value);
  } catch (e) {
    log(e);
    return value;
  }
}

/** Call `ready` with what the plugin `name` offers the others, before they get it. */
export function onPlugin(wanted: Record<string, (api: any) => void>): void {
  const dispatch = document.dispatchEvent;
  document.dispatchEvent = function (event: Event): boolean {
    const ready = event.type.startsWith(ANNOUNCE) ? wanted[event.type.slice(ANNOUNCE.length)] : undefined;
    const register = ready && (event as any).registrationHandler;
    if (typeof register === 'function') {
      const value = function (this: unknown, registrar: (provider: unknown) => Promise<any>) {
        return register.call(this, async (provider: unknown) => {
          const api = await registrar(provider);
          safely(() => ready!(api), undefined);
          return api;
        });
      };
      safely(() => void Object.defineProperty(event, 'registrationHandler', { configurable: true, value }), undefined);
    }
    return dispatch.call(this, event);
  };
}

/** What the carousel is shown with, in place of what the client has. */
export interface Filter {
  showSkins(skins: ClientSkin[]): ClientSkin[];
  showInfo(info: SelectorInfo): SelectorInfo;
  /** The player brought the skin `id` into the centre. 0: one that can't be selected. */
  view(id: number): void;
}

/**
 * Hear what the player brings into the centre of `carousel`, the component of the client that shows the skins.
 * Without the function it has for that, a pick is only heard of when the client sends it.
 */
function onView(carousel: any, view: (id: number) => void): void {
  const { setSkin } = carousel ?? {};
  if (typeof setSkin !== 'function' || setSkin.magnolia) return;
  carousel.setSkin = Object.assign(function (this: any, skin: any, ...more: any[]) {
    safely(() => {
      const selects = skin?.unlocked && typeof skin.id === 'number' && this.get?.('allowSkinSelection') !== false;
      view(selects ? skin.id : 0);
    }, undefined);
    return setSkin.call(this, skin, ...more);
  }, { magnolia: true });
}

/**
 * Put `filter` between the client and its carousel. `libs` is what `rcp-fe-common-libs` offers: its
 * `getDataBinding` gives each plugin its data. The result shows everything again.
 */
export function filterBinding(libs: any, filter: Filter): () => void {
  type Listener = { context: any; show: () => void };
  const listeners = new Set<Listener>();
  const kinds: Record<string, (data: any) => any> = {
    '/v1/skin-carousel-skins': (data) => filter.showSkins(data),
    '/v1/skin-selector-info': (data) => filter.showInfo(data),
  };

  const filtered = (binding: any) => {
    if (!binding || binding.magnolia) return binding;
    const { observe, unobserve } = binding;
    binding.magnolia = true;
    binding.observe = function (what: string, context: any, callback: any, ...more: any[]) {
      const change = kinds[what];
      if (!change || typeof callback !== 'function') return observe.call(this, what, context, callback, ...more);
      safely(() => onView(context, (id) => filter.view(id)), undefined);
      let latest: { data: any } | undefined;
      const show = () => latest && callback.call(context, safely(change, latest.data));
      listeners.add({ context, show });
      const receive = (data: any) => {
        latest = { data };
        return show();
      };
      return observe.call(this, what, context, receive, ...more);
    };
    binding.unobserve = function (what: string, context: any, ...more: any[]) {
      for (const l of listeners) if (l.context === context) listeners.delete(l);
      return unobserve?.call(this, what, context, ...more);
    };
    return binding;
  };

  const original = libs?.getDataBinding;
  if (typeof original !== 'function') {
    log('this version of the client has no getDataBinding: the carousel stays as it is');
    return () => {};
  }
  libs.getDataBinding = function (plugin: string, ...rest: any[]) {
    const made = original.call(this, plugin, ...rest);
    if (plugin !== CHAMP_SELECT_PLUGIN) return made;
    // What else the function has (`bindTo`) stays as it is.
    return Promise.resolve(made).then((bind) => new Proxy(bind, {
      apply(target, self, args) {
        const binding = Reflect.apply(target, self, args);
        return args[0] === CHAMP_SELECT ? filtered(binding) : binding;
      },
    }));
  };

  return () => {
    for (const { context, show } of [...listeners]) {
      if (!context?.isDestroyed && !context?.isDestroying) safely(show, undefined);
    }
  };
}

/** Let `translate` change the body of the requests that select a skin. */
export function onSelection(translate: (body: string) => string): void {
  const isSelection = (method: unknown, url: unknown) => /^patch$/i.test(String(method)) && String(url).endsWith(SELECTION);
  const changed = (body: any) => (typeof body === 'string' ? safely(translate, body) : body);

  const { open, send } = XMLHttpRequest.prototype;
  const selecting = new WeakSet<XMLHttpRequest>();
  XMLHttpRequest.prototype.open = function (this: XMLHttpRequest, method: string, url: string | URL, ...rest: any[]) {
    if (isSelection(method, url)) selecting.add(this);
    else selecting.delete(this);
    return (open as any).call(this, method, url, ...rest);
  };
  XMLHttpRequest.prototype.send = function (body?: any) {
    return send.call(this, selecting.has(this) ? changed(body) : body);
  };

  const { fetch } = window;
  window.fetch = Object.assign((input: any, init?: RequestInit) => {
    const url = typeof input === 'string' ? input : (input?.href ?? input?.url);
    return fetch.call(window, input, isSelection(init?.method, url) ? { ...init, body: changed(init!.body) } : init);
  }, fetch);
}

/** Hear of the events of the client, as its own page does: `heard[uri]` gets what is there now, `null` once gone. */
export function onEvents(heard: Record<string, (data: any) => void>): void {
  const receive = (message: MessageEvent) => {
    const raw = message.data;
    // Read only when it can be one of them: the client gets thousands.
    if (typeof raw !== 'string' || !Object.keys(heard).some((uri) => raw.includes(`"${uri}"`))) return;
    const event = JSON.parse(raw)?.[2];
    if (Object.hasOwn(heard, event?.uri)) heard[event.uri](event.eventType === 'Delete' ? null : event.data);
  };
  window.WebSocket = new Proxy(window.WebSocket, {
    construct(target, args, newTarget) {
      const socket: WebSocket = Reflect.construct(target, args, newTarget);
      socket.addEventListener('message', (message) => safely(() => receive(message), undefined));
      return socket;
    },
  });
}

/** What the client has at `path`, or `null`. */
export async function read<T>(path: string): Promise<T | null> {
  try {
    const res = await fetch(path);
    return res.ok ? await res.json() : null;
  } catch {
    return null;
  }
}
