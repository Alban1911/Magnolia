(() => {
  // src/bridge.ts
  var ORIGIN = "https://magnolia";
  function log(...args) {
    console.log("[Magnolia]", ...args);
  }
  async function get(path, init) {
    try {
      const res = await fetch(`${ORIGIN}${path}`, { cache: "no-store", ...init });
      return res.ok ? await res.json() : null;
    } catch {
      return null;
    }
  }
  var index = async () => await get("/index.json") ?? {};
  var ask = (message) => get("/event", {
    method: "POST",
    headers: { "Content-Type": "text/plain;charset=UTF-8" },
    body: JSON.stringify(message)
  });

  // src/client.ts
  var ANNOUNCE = "riotPlugin.announce:";
  var CHAMP_SELECT_PLUGIN = "rcp-fe-lol-champ-select";
  var CHAMP_SELECT = "/lol-champ-select";
  var SESSION = `${CHAMP_SELECT}/v1/session`;
  var PHASE = "/lol-gameflow/v1/gameflow-phase";
  var SELECTION = `${SESSION}/my-selection`;
  function safely(change, value) {
    try {
      return change(value);
    } catch (e) {
      log(e);
      return value;
    }
  }
  function onPlugin(wanted) {
    const dispatch = document.dispatchEvent;
    document.dispatchEvent = function(event) {
      const ready = event.type.startsWith(ANNOUNCE) ? wanted[event.type.slice(ANNOUNCE.length)] : undefined;
      const register = ready && event.registrationHandler;
      if (typeof register === "function") {
        const value = function(registrar) {
          return register.call(this, async (provider) => {
            const api = await registrar(provider);
            safely(() => ready(api), undefined);
            return api;
          });
        };
        safely(() => void Object.defineProperty(event, "registrationHandler", { configurable: true, value }), undefined);
      }
      return dispatch.call(this, event);
    };
  }
  function onView(carousel, view) {
    const { setSkin } = carousel ?? {};
    if (typeof setSkin !== "function" || setSkin.magnolia)
      return;
    carousel.setSkin = Object.assign(function(skin, ...more) {
      safely(() => {
        const selects = skin?.unlocked && typeof skin.id === "number" && this.get?.("allowSkinSelection") !== false;
        view(selects ? skin.id : 0);
      }, undefined);
      return setSkin.call(this, skin, ...more);
    }, { magnolia: true });
  }
  function filterBinding(libs, filter) {
    const listeners = new Set;
    const kinds = {
      "/v1/skin-carousel-skins": (data) => filter.showSkins(data),
      "/v1/skin-selector-info": (data) => filter.showInfo(data)
    };
    const filtered = (binding) => {
      if (!binding || binding.magnolia)
        return binding;
      const { observe, unobserve } = binding;
      binding.magnolia = true;
      binding.observe = function(what, context, callback, ...more) {
        const change = kinds[what];
        if (!change || typeof callback !== "function")
          return observe.call(this, what, context, callback, ...more);
        safely(() => onView(context, (id) => filter.view(id)), undefined);
        let latest;
        const show = () => latest && callback.call(context, safely(change, latest.data));
        listeners.add({ context, show });
        const receive = (data) => {
          latest = { data };
          return show();
        };
        return observe.call(this, what, context, receive, ...more);
      };
      binding.unobserve = function(what, context, ...more) {
        for (const l of listeners)
          if (l.context === context)
            listeners.delete(l);
        return unobserve?.call(this, what, context, ...more);
      };
      return binding;
    };
    const original = libs?.getDataBinding;
    if (typeof original !== "function") {
      log("this version of the client has no getDataBinding: the carousel stays as it is");
      return () => {};
    }
    libs.getDataBinding = function(plugin, ...rest) {
      const made = original.call(this, plugin, ...rest);
      if (plugin !== CHAMP_SELECT_PLUGIN)
        return made;
      return Promise.resolve(made).then((bind) => new Proxy(bind, {
        apply(target, self, args) {
          const binding = Reflect.apply(target, self, args);
          return args[0] === CHAMP_SELECT ? filtered(binding) : binding;
        }
      }));
    };
    return () => {
      for (const { context, show } of [...listeners]) {
        if (!context?.isDestroyed && !context?.isDestroying)
          safely(show, undefined);
      }
    };
  }
  function onSelection(translate) {
    const isSelection = (method, url) => /^patch$/i.test(String(method)) && String(url).endsWith(SELECTION);
    const changed = (body) => typeof body === "string" ? safely(translate, body) : body;
    const { open, send } = XMLHttpRequest.prototype;
    const selecting = new WeakSet;
    XMLHttpRequest.prototype.open = function(method, url, ...rest) {
      if (isSelection(method, url))
        selecting.add(this);
      else
        selecting.delete(this);
      return open.call(this, method, url, ...rest);
    };
    XMLHttpRequest.prototype.send = function(body) {
      return send.call(this, selecting.has(this) ? changed(body) : body);
    };
    const { fetch: fetch2 } = window;
    window.fetch = Object.assign((input, init) => {
      const url = typeof input === "string" ? input : input?.href ?? input?.url;
      return fetch2.call(window, input, isSelection(init?.method, url) ? { ...init, body: changed(init.body) } : init);
    }, fetch2);
  }
  function onEvents(heard) {
    const receive = (message) => {
      const raw = message.data;
      if (typeof raw !== "string" || !Object.keys(heard).some((uri) => raw.includes(`"${uri}"`)))
        return;
      const event = JSON.parse(raw)?.[2];
      if (Object.hasOwn(heard, event?.uri))
        heard[event.uri](event.eventType === "Delete" ? null : event.data);
    };
    window.WebSocket = new Proxy(window.WebSocket, {
      construct(target, args, newTarget) {
        const socket = Reflect.construct(target, args, newTarget);
        socket.addEventListener("message", (message) => safely(() => receive(message), undefined));
        return socket;
      }
    });
  }
  async function read(path) {
    try {
      const res = await fetch(path);
      return res.ok ? await res.json() : null;
    } catch {
      return null;
    }
  }

  // src/skins.ts
  var FIRST_CUSTOM = 900;
  var LAST_CALL_MS = 1e4;
  var LAST_CALL_PART = 0.4;
  var QUICK_LAST_CALL_MS = 2000;
  var isCustom = (id) => id % 1000 >= FIRST_CUSTOM;
  var championOf = (id) => Math.floor(id / 1000);
  var me = (session) => session?.myTeam?.find((p) => p.cellId === session.localPlayerCellId);
  function tooLate(timer, quick = false, now = Date.now()) {
    if (timer?.phase === "GAME_STARTING")
      return true;
    if (timer?.phase !== "FINALIZATION" || timer.isInfinite)
      return false;
    const passed = timer.internalNowInEpochMs ? now - timer.internalNowInEpochMs : 0;
    const left = (timer.adjustedTimeLeftInPhase ?? 0) - passed;
    const last = Math.min(LAST_CALL_MS, (timer.totalTimeInPhase ?? Infinity) * LAST_CALL_PART);
    return left < (quick ? Math.min(last, QUICK_LAST_CALL_MS) : last);
  }
  function owned(skins) {
    const ids = new Set;
    for (const skin of skins) {
      if (skin.unlocked || skin.isBase)
        ids.add(skin.id);
      for (const chroma of skin.childSkins ?? [])
        if (chroma.unlocked)
          ids.add(chroma.id);
    }
    return ids;
  }
  function officialFor(injectsOn, champion, selected, has) {
    const ours = championOf(selected) === champion;
    if (!injectsOn.length)
      return ours ? selected : champion * 1000;
    if (ours && injectsOn.includes(selected % 1000))
      return selected;
    const sorted = [...injectsOn].sort((a, b) => a - b).map((n) => champion * 1000 + n);
    return sorted.find((id) => has.has(id)) ?? 0;
  }
  var BACKGROUNDS = [
    "splashPath",
    "uncenteredSplashPath",
    "centeredSplashPath",
    "loadScreenPath",
    "loadscreenPath",
    "groupSplash"
  ];
  var VIDEOS = ["splashVideoPath", "collectionSplashVideoPath"];
  var TILES = ["tilePath", "cardSplashPath", "iconPath", "squarePortraitPath"];
  function asClientSkin(custom, like) {
    const skin = {
      ...like,
      id: custom.id,
      name: custom.name,
      isBase: false,
      unlocked: true,
      disabled: false,
      isChampionUnlocked: true,
      stillObtainable: false,
      ownership: {
        ...like.ownership,
        owned: true,
        loyaltyReward: false,
        xboxGPReward: false,
        rental: { rented: false }
      },
      childSkins: [],
      emblems: [],
      chromaPreviewPath: null
    };
    const put = (keys, value) => keys.forEach((key) => {
      if (key in like)
        skin[key] = value;
    });
    if (custom.bgUrl) {
      put(BACKGROUNDS, custom.bgUrl);
      put(VIDEOS, null);
    }
    if (custom.tileUrl)
      put(TILES, custom.tileUrl);
    return skin;
  }
  function withCustoms(skins, champion, customs) {
    if (!skins.length || !customs.length || championOf(skins[0].id) !== champion)
      return skins;
    const has = owned(skins);
    const base = skins.find((s) => s.isBase) ?? skins[0];
    const made = customs.flatMap((custom) => {
      const id = officialFor(custom.injectsOn, champion, base.id, has);
      if (!id)
        return [];
      const like = skins.find((s) => s.id === id || s.childSkins?.some((c) => c.id === id)) ?? base;
      return [asClientSkin(custom, like)];
    });
    const at = skins.indexOf(base) + 1;
    return [...skins.slice(0, at), ...made, ...skins.slice(at)];
  }

  // src/picker.ts
  var LOOK_EVERY_MS = 1000;
  var FOLLOW_EVERY_MS = 400;
  var MEANT_AFTER_MS = 120;
  var OVER = ["None", "Lobby", "Matchmaking", "ReadyCheck"];

  class Picker {
    world;
    index = {};
    version;
    session = null;
    champion = 0;
    selected = 0;
    skins = [];
    wanted;
    told;
    isNew = false;
    telling = false;
    ready = new Set;
    slow = false;
    preparing = 0;
    views = 0;
    looking = false;
    constructor(world) {
      this.world = world;
    }
    showSkins(skins) {
      if (!Array.isArray(skins))
        return skins;
      this.skins = skins;
      return withCustoms(skins, this.champion, this.customs());
    }
    showInfo(info) {
      if (!info || typeof info !== "object")
        return info;
      this.selected = info.selectedSkinId ?? 0;
      return this.wanted && this.isSeen(this.wanted) ? { ...info, selectedSkinId: this.wanted.id } : info;
    }
    async view(id) {
      if (!id)
        return;
      const view = ++this.views;
      await this.world.wait(MEANT_AFTER_MS);
      if (view !== this.views || !this.session)
        return;
      const custom = isCustom(id) ? this.pickable(id)?.custom : null;
      if (custom === undefined || !custom && !this.wanted || this.isLate(custom))
        return;
      this.wanted = custom;
      this.tell();
    }
    translate(body) {
      let asked;
      try {
        asked = JSON.parse(body);
      } catch {
        return body;
      }
      const id = asked?.selectedSkinId;
      if (typeof id !== "number" || id <= 0)
        return body;
      if (!isCustom(id)) {
        if (this.wanted)
          setTimeout(() => this.choose(null));
        return body;
      }
      let pick = this.pickable(id);
      if (pick && !this.stillWants(pick.custom) && this.isLate(pick.custom))
        pick = undefined;
      setTimeout(() => pick ? this.choose(pick.custom) : this.world.replay());
      return JSON.stringify({ ...asked, selectedSkinId: pick?.official || this.selected || this.champion * 1000 });
    }
    onPhase(phase) {
      if (!OVER.includes(phase))
        return;
      this.onSession(null);
      this.forget();
    }
    onSession(next) {
      const before = this.session;
      this.session = next;
      if (!next) {
        this.champion = 0;
        this.wanted = undefined;
        this.prepare();
        return;
      }
      const isNew = !before || !!next.gameId && !!before.gameId && next.gameId !== before.gameId;
      const champion = me(next)?.championId ?? 0;
      if (isNew) {
        this.isNew = true;
        this.wanted = undefined;
        this.told = undefined;
      }
      if (champion !== this.champion) {
        this.champion = champion;
        if (this.wanted)
          this.forget();
        this.world.replay();
      }
      this.prepare();
      this.look();
    }
    choose(custom) {
      if (!this.stillWants(custom) && this.isLate(custom)) {
        this.world.replay();
        return;
      }
      this.wanted = custom;
      this.world.replay();
      this.tell();
    }
    prepare() {
      const player = me(this.session);
      const championId = player?.championId || player?.championPickIntent || 0;
      if (championId === this.preparing)
        return;
      this.preparing = championId;
      this.world.ask({ event: "champion", championId });
    }
    forget() {
      this.wanted = null;
      this.told = undefined;
      this.tell();
    }
    async tell() {
      if (this.telling)
        return;
      this.telling = true;
      try {
        while (this.wanted !== undefined && this.told !== (this.wanted?.modId ?? null)) {
          const custom = this.wanted;
          this.slow ||= !!custom && !this.ready.has(custom.modId);
          const reply = await this.world.ask(custom ? { event: "select", modId: custom.modId, championId: this.champion, gameId: this.session?.gameId ?? 0 } : { event: "clear" });
          this.told = reply?.ok ? custom?.modId ?? null : undefined;
          if (!this.stillWants(custom))
            continue;
          if (!custom) {
            if (!reply?.ok)
              return;
            continue;
          }
          const problem = reply?.ok ? await this.follow(custom) : reply?.error ?? "Magnolia does not answer.";
          if (!this.stillWants(custom))
            continue;
          if (problem) {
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
    async follow(custom) {
      while (this.stillWants(custom)) {
        const now = await this.world.ask({ event: "status" });
        if (!now)
          return "Magnolia was closed.";
        if (!now.busy) {
          return now.pick?.modId === custom.modId ? undefined : `${custom.name} could not be installed. Magnolia says why.`;
        }
        await this.world.wait(FOLLOW_EVERY_MS);
      }
      return;
    }
    async look() {
      if (this.looking)
        return;
      this.looking = true;
      try {
        while (this.session) {
          const now = await this.world.ask({ event: "status" });
          if (now)
            this.prepare();
          else
            this.preparing = 0;
          this.ready = new Set(now?.ready);
          if (now?.version !== this.version)
            await this.load(now?.version);
          if (this.isNew) {
            this.isNew = false;
            this.takeOver(now?.pick);
          } else if (now && !this.telling) {
            if (this.wanted && !now.busy && now.pick?.modId !== this.wanted.modId) {
              this.wanted = null;
              this.told = null;
              this.world.replay();
            }
            this.tell();
          }
          if (!this.telling)
            this.slow = !!now?.busy;
          await this.world.wait(LOOK_EVERY_MS);
        }
      } finally {
        this.looking = false;
      }
    }
    takeOver(pick) {
      if (this.wanted !== undefined)
        return;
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
    async load(version) {
      this.index = version === undefined ? {} : await this.world.index();
      this.version = version;
      const wanted = this.wanted;
      if (wanted)
        this.wanted = this.customs().find((c) => c.modId === wanted.modId) ?? null;
      this.world.replay();
    }
    stillWants(custom) {
      return this.wanted !== undefined && this.wanted?.modId === custom?.modId;
    }
    customs() {
      return this.index[this.champion] ?? [];
    }
    pickable(id) {
      const custom = this.customs().find((c) => c.id === id);
      const official = custom && officialFor(custom.injectsOn, this.champion, this.selected, owned(this.skins));
      return custom && official ? { custom, official } : undefined;
    }
    isLate(next) {
      return tooLate(this.session?.timer, !this.slow && (!next || this.ready.has(next.modId)));
    }
    isSeen(custom) {
      return !this.isLate(null) || officialFor(custom.injectsOn, this.champion, this.selected, new Set) !== 0;
    }
  }

  // src/index.ts
  function start() {
    let replay = () => {};
    const picker = new Picker({
      ask,
      index,
      replay: () => replay(),
      log,
      wait: (ms) => new Promise((done) => setTimeout(done, ms))
    });
    onPlugin({
      "rcp-fe-common-libs": (libs) => {
        replay = filterBinding(libs, picker);
      }
    });
    onSelection((body) => picker.translate(body));
    onEvents({
      [SESSION]: (session) => picker.onSession(session),
      [PHASE]: (phase) => picker.onPhase(phase)
    });
    read(PHASE).then(async (phase) => {
      if (phase)
        picker.onPhase(phase);
      const session = phase === "ChampSelect" ? await read(SESSION) : null;
      if (session)
        picker.onSession(session);
    });
  }
  if (!window.magnolia) {
    window.magnolia = true;
    start();
  }
})();
