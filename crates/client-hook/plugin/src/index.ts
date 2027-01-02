/** Magnolia's custom skins in the champion select of the League client. Run before the client's own scripts. */
import { ask, index, log } from './bridge';
import { filterBinding, onEvents, onPlugin, onSelection, PHASE, read, SESSION } from './client';
import { Picker } from './picker';
import type { Session } from './types';

declare global {
  interface Window {
    magnolia?: boolean;
  }
}

function start(): void {
  let replay = () => {};
  const picker = new Picker({
    ask,
    index,
    replay: () => replay(),
    log,
    wait: (ms) => new Promise((done) => setTimeout(done, ms)),
  });
  onPlugin({
    'rcp-fe-common-libs': (libs) => { replay = filterBinding(libs, picker); },
  });
  onSelection((body) => picker.translate(body));
  onEvents({
    [SESSION]: (session) => picker.onSession(session),
    [PHASE]: (phase) => picker.onPhase(phase),
  });
  // Loaded in the middle of something.
  void read<string>(PHASE).then(async (phase) => {
    if (phase) picker.onPhase(phase);
    const session = phase === 'ChampSelect' ? await read<Session>(SESSION) : null;
    if (session) picker.onSession(session);
  });
}

if (!window.magnolia) {
  window.magnolia = true;
  start();
}
