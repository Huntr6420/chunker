import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const app = require('./app.js');

test('parsePositiveSafeIntegerMib rejects invalid strings without rounding and accepts 500', () => {
  for (const bad of [
    '',
    '0',
    '-1',
    '1.5',
    'abc',
    '1.00000000000000001',
    '9007199254740993',
  ]) {
    const res = app.parsePositiveSafeIntegerMib(bad);
    assert.equal(res.ok, false, `expected rejection for ${JSON.stringify(bad)}`);
  }

  const ok = app.parsePositiveSafeIntegerMib('500');
  assert.deepEqual(ok, { ok: true, value: 500 });
});

test('merge overwrite consent: decline sends one force:false call and no retry', async () => {
  const invokes = [];
  const asks = [];
  const lockEvents = [];
  let shuttingDown = false;

  const outcome = await app.executeMergeWithConsent({
    bundlePath: '/work/source.bin.chunks',
    outputPath: null,
    createProgressChannel: () => ({ id: 'chan-1' }),
    isShuttingDown: () => shuttingDown,
    onLockChange: (locked) => lockEvents.push(locked),
    invoke: async (cmd, args) => {
      invokes.push({ cmd, args });
      throw {
        code: 'DestinationAlreadyExists',
        message: 'File already exists: /work/resolved_from_core.bin',
        path: '/work/resolved_from_core.bin',
      };
    },
    ask: async (msg, opts) => {
      assert.deepEqual(lockEvents, [true]);
      asks.push({ msg, opts });
      return false;
    },
  });

  assert.equal(outcome.status, 'declined');
  assert.equal(invokes.length, 1);
  assert.equal(invokes[0].cmd, 'run_merge');
  assert.equal(invokes[0].args.force, false);
  assert.equal(invokes[0].args.bundlePath, '/work/source.bin.chunks');
  assert.equal(invokes[0].args.outputPath, null);
  assert.equal(asks.length, 1);
  assert.equal(
    asks[0].msg,
    'Destination already exists:\n/work/resolved_from_core.bin\n\nOverwrite existing file?',
  );
  assert.deepEqual(asks[0].opts, { title: 'Confirm Overwrite', kind: 'warning' });
  assert.deepEqual(lockEvents, [true, false]);
});

test('merge overwrite consent: accept retries once with force:true and exact returned path', async () => {
  const invokes = [];
  const lockEvents = [];
  let asks = 0;

  const outcome = await app.executeMergeWithConsent({
    bundlePath: '/work/source.bin.chunks',
    outputPath: '/work/user_selected_dir',
    createProgressChannel: () => ({ id: `chan-${invokes.length + 1}` }),
    isShuttingDown: () => false,
    onLockChange: (locked) => lockEvents.push(locked),
    invoke: async (cmd, args) => {
      invokes.push({ cmd, args });
      if (invokes.length === 1) {
        throw {
          code: 'DestinationAlreadyExists',
          message: 'File already exists: /work/user_selected_dir/original_name.bin',
          path: '/work/user_selected_dir/original_name.bin',
        };
      }
      return { destination_path: '/work/user_selected_dir/original_name.bin' };
    },
    ask: async (_msg, opts) => {
      assert.deepEqual(opts, { title: 'Confirm Overwrite', kind: 'warning' });
      assert.deepEqual(lockEvents, [true]);
      asks += 1;
      return true;
    },
  });

  assert.equal(asks, 1);
  assert.equal(outcome.status, 'ok');
  assert.deepEqual(outcome.result, {
    destination_path: '/work/user_selected_dir/original_name.bin',
  });
  assert.equal(invokes.length, 2);
  assert.equal(invokes[0].cmd, 'run_merge');
  assert.equal(invokes[0].args.force, false);
  assert.equal(invokes[0].args.bundlePath, '/work/source.bin.chunks');
  assert.equal(invokes[0].args.outputPath, '/work/user_selected_dir');

  assert.equal(invokes[1].cmd, 'run_merge');
  assert.equal(invokes[1].args.force, true);
  assert.equal(invokes[1].args.bundlePath, '/work/source.bin.chunks');
  assert.equal(invokes[1].args.outputPath, '/work/user_selected_dir/original_name.bin');
  assert.deepEqual(lockEvents, [true, false]);
});

test('merge overwrite consent: null or empty path never prompts or retries', async () => {
  for (const badPath of [null, '']) {
    let askCount = 0;
    const invokes = [];
    const outcome = await app.executeMergeWithConsent({
      bundlePath: '/work/source.bin.chunks',
      outputPath: null,
      createProgressChannel: () => ({}),
      isShuttingDown: () => false,
      onLockChange: () => {},
      invoke: async (cmd, args) => {
        invokes.push({ cmd, args });
        throw {
          code: 'DestinationAlreadyExists',
          message: 'File already exists: /work/nonutf8?.bin',
          path: badPath,
        };
      },
      ask: async () => {
        askCount += 1;
        return true;
      },
    });
    assert.equal(outcome.status, 'error');
    assert.equal(askCount, 0);
    assert.equal(invokes.length, 1);
  }
});

test('merge overwrite consent: second error on retry never prompts again, and shutdown during dialog skips retry and keeps lock', async () => {
  // 1. Second error after force retry never prompts again.
  let asks = 0;
  let invokes = 0;
  const secondErrOutcome = await app.executeMergeWithConsent({
    bundlePath: '/work/source.bin.chunks',
    outputPath: null,
    createProgressChannel: () => ({}),
    isShuttingDown: () => false,
    onLockChange: () => {},
    invoke: async () => {
      invokes += 1;
      throw {
        code: 'DestinationAlreadyExists',
        message: 'File already exists: /work/other.bin',
        path: '/work/other.bin',
      };
    },
    ask: async () => {
      asks += 1;
      return true;
    },
  });
  assert.equal(secondErrOutcome.status, 'error');
  assert.equal(asks, 1);
  assert.equal(invokes, 2);

  // 2. Shutdown arriving while confirmation dialog is open skips retry and preserves lock.
  let shutdown = false;
  let retryInvoked = false;
  const locks = [];
  const shutdownOutcome = await app.executeMergeWithConsent({
    bundlePath: '/work/source.bin.chunks',
    outputPath: null,
    createProgressChannel: () => ({}),
    isShuttingDown: () => shutdown,
    onLockChange: (v) => locks.push(v),
    invoke: async () => {
      if (retryInvoked) {
        throw new Error('unexpected retry');
      }
      retryInvoked = true;
      throw {
        code: 'DestinationAlreadyExists',
        message: 'File already exists: /work/out.bin',
        path: '/work/out.bin',
      };
    },
    ask: async () => {
      shutdown = true;
      return true;
    },
  });
  assert.equal(shutdownOutcome.status, 'shutdown');
  assert.deepEqual(locks, [true]);
});

test('deriveStatusView formats finalizing, empty success, zero-safe progress, and reuse count', () => {
  const finalizing = app.deriveStatusView({
    phase: 'running',
    operation: 'Split',
    progress: {
      operation: 'Split',
      current_chunk: 1,
      total_chunks: 2,
      bytes_processed: 2048,
      total_bytes: 2048,
    },
    shutdownPending: false,
    detail: '',
    reusedChunks: 0,
  });
  assert.equal(finalizing.badge, 'Finalizing');
  assert.equal(finalizing.chunkText, '2 / 2 chunks');
  assert.equal(finalizing.percent, 100);

  const emptyDone = app.deriveStatusView({
    phase: 'success',
    operation: 'Split',
    progress: null,
    shutdownPending: false,
    detail: 'Created bundle: /tmp/empty.bin.chunks',
    reusedChunks: 0,
  });
  assert.equal(emptyDone.chunkText, '0 / 0 chunks');
  assert.equal(emptyDone.bytesText, '0 bytes');
  assert.equal(emptyDone.percent, 0);
  assert.equal(emptyDone.reuseText, '');

  const reusedDone = app.deriveStatusView({
    phase: 'success',
    operation: 'Split',
    progress: null,
    shutdownPending: false,
    detail: 'Created bundle: /tmp/sample.bin.chunks',
    reusedChunks: 3,
  });
  assert.equal(reusedDone.reuseText, 'Reused chunks: 3');
});

function createDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function createFakeDom() {
  const byId = new Map();
  const byClass = new Map();

  function makeElement(id, classes = [], dataset = {}) {
    const classSet = new Set(classes);
    const listeners = new Map();
    const attrs = new Map();
    const el = {
      id,
      value: '',
      disabled: false,
      hidden: false,
      textContent: '',
      className: classes.join(' '),
      dataset: { ...dataset },
      classList: {
        toggle(cls, force) {
          const on = force !== undefined ? Boolean(force) : !classSet.has(cls);
          if (on) {
            classSet.add(cls);
          } else {
            classSet.delete(cls);
          }
          el.className = Array.from(classSet).join(' ');
          return on;
        },
        contains(cls) {
          return classSet.has(cls);
        },
      },
      setAttribute(name, val) {
        attrs.set(name, String(val));
      },
      getAttribute(name) {
        return attrs.get(name) ?? null;
      },
      addEventListener(type, fn) {
        if (!listeners.has(type)) {
          listeners.set(type, []);
        }
        listeners.get(type).push(fn);
      },
      async trigger(type) {
        const handlers = listeners.get(type) || [];
        for (const fn of handlers) {
          await fn({ target: el });
        }
      },
    };
    if (id) {
      byId.set(id, el);
    }
    for (const cls of classes) {
      if (!byClass.has(cls)) {
        byClass.set(cls, []);
      }
      byClass.get(cls).push(el);
    }
    return el;
  }

  for (const tab of ['split', 'verify', 'merge']) {
    makeElement(`tab-${tab}`, ['tab-button'], { tab });
    const panel = makeElement(`panel-${tab}`, ['tab-panel'], { panel: tab });
    panel.hidden = tab !== 'split';
  }

  for (const id of [
    'split-input-path',
    'split-pick-input',
    'split-output-dir',
    'split-pick-output',
    'split-clear-output',
    'split-submit',
    'verify-bundle-path',
    'verify-pick-bundle',
    'verify-submit',
    'merge-bundle-path',
    'merge-pick-bundle',
    'merge-output-path',
    'merge-pick-output',
    'merge-clear-output',
    'merge-submit',
    'status-badge',
    'cancel-button',
    'status-chunks',
    'status-bytes',
    'status-progress',
    'status-message',
    'status-reuse',
  ]) {
    makeElement(id);
  }
  const chunkSizeEl = makeElement('split-chunk-size');
  chunkSizeEl.value = '500';

  const winListeners = new Map();
  const win = {
    addEventListener(type, fn) {
      if (!winListeners.has(type)) {
        winListeners.set(type, []);
      }
      winListeners.get(type).push(fn);
    },
    trigger(type) {
      for (const fn of winListeners.get(type) || []) {
        fn();
      }
    },
  };

  const doc = {
    getElementById(id) {
      return byId.get(id) || null;
    },
    querySelectorAll(selector) {
      const cls = selector.startsWith('.') ? selector.slice(1) : selector;
      return byClass.get(cls) || [];
    },
  };

  return { doc, win, el: Object.fromEntries(byId.entries()) };
}

function createFakeTauri(overrides = {}) {
  const eventListeners = new Map();
  class FakeChannel {
    constructor() {
      this.onmessage = () => {};
    }
  }
  const tauri = {
    core: {
      Channel: FakeChannel,
      invoke: overrides.invoke || (async () => ({})),
    },
    dialog: {
      open: overrides.open || (async () => null),
      save: overrides.save || (async () => null),
      ask: overrides.ask || (async () => false),
    },
    event: {
      listen: async (name, cb) => {
        eventListeners.set(name, cb);
        return () => {
          eventListeners.delete(name);
        };
      },
    },
    emitEvent(name, payload) {
      const cb = eventListeners.get(name);
      if (cb) {
        cb({ payload });
      }
    },
  };
  return tauri;
}

test('ui submit and picker handlers preserve trailing-space paths and send null for empty optional outputs', async () => {
  const calls = [];
  const { doc, win, el } = createFakeDom();
  const tauri = createFakeTauri({
    invoke: async (cmd, args) => {
      calls.push({ cmd, args });
      if (cmd === 'run_split') {
        return { bundle_path: `${args.inputPath}.chunks`, reused_chunks: 0 };
      }
      if (cmd === 'run_verify') {
        return { bundle_path: args.bundlePath };
      }
      if (cmd === 'run_merge') {
        if (!args.force) {
          throw {
            code: 'DestinationAlreadyExists',
            message: 'File already exists',
            path: '/tmp/dest /existing ',
          };
        }
        return { destination_path: args.outputPath };
      }
      throw new Error(`unexpected command ${cmd}`);
    },
    open: async ({ title }) => {
      if (title === 'Select File to Split') return '/tmp/input ';
      if (title === 'Select Output Folder') return '/tmp/out ';
      return '/tmp/bundle ';
    },
    save: async () => '/tmp/dest ',
    ask: async () => true,
  });

  app.mountUi({ document: doc, window: win, tauri });

  await el['split-pick-input'].trigger('click');
  await el['split-pick-output'].trigger('click');
  assert.equal(el['split-input-path'].value, '/tmp/input ');
  assert.equal(el['split-output-dir'].value, '/tmp/out ');
  await el['split-submit'].trigger('click');

  el['split-clear-output'].trigger('click');
  await el['split-submit'].trigger('click');

  await el['verify-pick-bundle'].trigger('click');
  assert.equal(el['verify-bundle-path'].value, '/tmp/bundle ');
  await el['verify-submit'].trigger('click');

  await el['merge-pick-bundle'].trigger('click');
  await el['merge-pick-output'].trigger('click');
  assert.equal(el['merge-bundle-path'].value, '/tmp/bundle ');
  assert.equal(el['merge-output-path'].value, '/tmp/dest ');
  await el['merge-submit'].trigger('click');

  el['merge-clear-output'].trigger('click');
  await el['merge-submit'].trigger('click');

  assert.equal(calls.length, 7);
  assert.equal(calls[0].cmd, 'run_split');
  assert.equal(calls[0].args.inputPath, '/tmp/input ');
  assert.equal(calls[0].args.outputDir, '/tmp/out ');

  assert.equal(calls[1].cmd, 'run_split');
  assert.equal(calls[1].args.inputPath, '/tmp/input ');
  assert.equal(calls[1].args.outputDir, null);

  assert.equal(calls[2].cmd, 'run_verify');
  assert.equal(calls[2].args.bundlePath, '/tmp/bundle ');

  assert.equal(calls[3].cmd, 'run_merge');
  assert.equal(calls[3].args.bundlePath, '/tmp/bundle ');
  assert.equal(calls[3].args.outputPath, '/tmp/dest ');
  assert.equal(calls[3].args.force, false);

  assert.equal(calls[4].cmd, 'run_merge');
  assert.equal(calls[4].args.bundlePath, '/tmp/bundle ');
  assert.equal(calls[4].args.outputPath, '/tmp/dest /existing ');
  assert.equal(calls[4].args.force, true);

  assert.equal(calls[5].cmd, 'run_merge');
  assert.equal(calls[5].args.outputPath, null);
  assert.equal(calls[5].args.force, false);

  assert.equal(calls[6].cmd, 'run_merge');
  assert.equal(calls[6].args.outputPath, '/tmp/dest /existing ');
  assert.equal(calls[6].args.force, true);
});

test('merge overwrite consent: dialog.ask rejection shows error, skips retry, and unlocks ordinary form', async () => {
  const calls = [];
  const { doc, win, el } = createFakeDom();
  const tauri = createFakeTauri({
    invoke: async (cmd, args) => {
      calls.push({ cmd, args });
      throw {
        code: 'DestinationAlreadyExists',
        message: 'File already exists: /work/existing.bin',
        path: '/work/existing.bin',
      };
    },
    ask: async () => {
      throw new Error('Dialog service disconnected');
    },
  });

  app.mountUi({ document: doc, window: win, tauri });
  el['merge-bundle-path'].value = '/work/existing.bin.chunks';
  await el['merge-submit'].trigger('click');

  assert.equal(calls.length, 1);
  assert.equal(el['status-badge'].textContent, 'Error');
  assert.equal(el['status-message'].textContent, 'Dialog service disconnected');
  assert.equal(el['merge-submit'].disabled, false);
  assert.equal(el['split-submit'].disabled, false);
  assert.equal(el['cancel-button'].disabled, true);
});

test('merge overwrite consent: dialog.ask rejection during shutdown keeps lock and shutdown state without retry', async () => {
  const calls = [];
  const { doc, win, el } = createFakeDom();
  const tauri = createFakeTauri({
    invoke: async (cmd, args) => {
      calls.push({ cmd, args });
      throw {
        code: 'DestinationAlreadyExists',
        message: 'File already exists: /work/existing.bin',
        path: '/work/existing.bin',
      };
    },
    ask: async () => {
      tauri.emitEvent('cancelling-on-close', {});
      throw new Error('Dialog closed by shutdown');
    },
  });

  app.mountUi({ document: doc, window: win, tauri });
  await Promise.resolve();
  el['merge-bundle-path'].value = '/work/existing.bin.chunks';
  await el['merge-submit'].trigger('click');

  assert.equal(calls.length, 1);
  assert.equal(el['status-badge'].textContent, 'Closing');
  assert.equal(el['status-message'].textContent, 'Shutdown in progress; operation cancelled.');
  assert.equal(el['merge-submit'].disabled, true);
  assert.equal(el['split-submit'].disabled, true);
  assert.equal(el['cancel-button'].disabled, true);
});

test('file, folder, and save pickers recover cleanly from rejections and keep existing paths intact', async () => {
  const { doc, win, el } = createFakeDom();
  const tauri = createFakeTauri({
    open: async ({ title }) => {
      throw new Error(`Open failed for ${title}`);
    },
    save: async () => {
      throw new Error('Save dialog crashed');
    },
  });

  app.mountUi({ document: doc, window: win, tauri });
  el['split-input-path'].value = '/keep/input.bin ';
  el['split-output-dir'].value = '/keep/out ';
  el['verify-bundle-path'].value = '/keep/verify.chunks';
  el['merge-bundle-path'].value = '/keep/merge.chunks';
  el['merge-output-path'].value = '/keep/merged.bin';

  await el['split-pick-input'].trigger('click');
  assert.equal(el['split-input-path'].value, '/keep/input.bin ');
  assert.equal(el['status-badge'].textContent, 'Error');
  assert.equal(el['status-message'].textContent, 'Open failed for Select File to Split');
  assert.equal(el['split-submit'].disabled, false);

  await el['split-pick-output'].trigger('click');
  assert.equal(el['split-output-dir'].value, '/keep/out ');
  assert.equal(el['status-message'].textContent, 'Open failed for Select Output Folder');
  assert.equal(el['split-submit'].disabled, false);

  await el['verify-pick-bundle'].trigger('click');
  assert.equal(el['verify-bundle-path'].value, '/keep/verify.chunks');
  assert.equal(el['status-message'].textContent, 'Open failed for Select Bundle Folder');
  assert.equal(el['verify-submit'].disabled, false);

  await el['merge-pick-bundle'].trigger('click');
  assert.equal(el['merge-bundle-path'].value, '/keep/merge.chunks');
  assert.equal(el['status-message'].textContent, 'Open failed for Select Bundle Folder');
  assert.equal(el['merge-submit'].disabled, false);

  await el['merge-pick-output'].trigger('click');
  assert.equal(el['merge-output-path'].value, '/keep/merged.bin');
  assert.equal(el['status-badge'].textContent, 'Error');
  assert.equal(el['status-message'].textContent, 'Save dialog crashed');
  assert.equal(el['merge-submit'].disabled, false);
});

test('late picker resolution or rejection after work or shutdown begins preserves active and shutdown state', async () => {
  // 1. Late open resolve and rejection while a Verify job is actively running.
  const openDeferred1 = createDeferred();
  const openDeferred2 = createDeferred();
  const verifyDeferred = createDeferred();
  let openCalls = 0;

  const dom1 = createFakeDom();
  const tauri1 = createFakeTauri({
    open: () => {
      openCalls += 1;
      return openCalls === 1 ? openDeferred1.promise : openDeferred2.promise;
    },
    invoke: async () => verifyDeferred.promise,
  });

  app.mountUi({ document: dom1.doc, window: dom1.win, tauri: tauri1 });
  dom1.el['split-input-path'].value = '/original/input.bin';
  dom1.el['split-output-dir'].value = '/original/out';
  dom1.el['verify-bundle-path'].value = '/work/bundle.chunks';

  const pendingPick1 = dom1.el['split-pick-input'].trigger('click');
  const pendingPick2 = dom1.el['split-pick-output'].trigger('click');
  const runningVerify = dom1.el['verify-submit'].trigger('click');

  assert.equal(dom1.el['status-badge'].textContent, 'Verify');
  assert.equal(dom1.el['verify-submit'].disabled, true);

  openDeferred1.resolve('/late/ignored.bin');
  openDeferred2.reject(new Error('late open failure'));
  await pendingPick1;
  await pendingPick2;

  assert.equal(dom1.el['split-input-path'].value, '/original/input.bin');
  assert.equal(dom1.el['split-output-dir'].value, '/original/out');
  assert.equal(dom1.el['status-badge'].textContent, 'Verify');
  assert.equal(dom1.el['status-message'].textContent, 'Verify in progress...');
  assert.equal(dom1.el['verify-submit'].disabled, true);

  verifyDeferred.resolve({ bundle_path: '/work/bundle.chunks' });
  await runningVerify;
  assert.equal(dom1.el['status-badge'].textContent, 'Completed');

  // 2. Late save rejection after shutdown has begun leaves shutdown lock and message intact.
  const saveDeferred = createDeferred();
  const dom2 = createFakeDom();
  const tauri2 = createFakeTauri({
    save: () => saveDeferred.promise,
  });

  app.mountUi({ document: dom2.doc, window: dom2.win, tauri: tauri2 });
  await Promise.resolve();
  dom2.el['merge-output-path'].value = '/original/merged.bin';
  const pendingSave = dom2.el['merge-pick-output'].trigger('click');

  tauri2.emitEvent('cancelling-on-close', {});
  assert.equal(dom2.el['status-badge'].textContent, 'Closing');
  assert.equal(dom2.el['merge-submit'].disabled, true);

  saveDeferred.reject(new Error('late save error during shutdown'));
  await pendingSave;

  assert.equal(dom2.el['merge-output-path'].value, '/original/merged.bin');
  assert.equal(dom2.el['status-badge'].textContent, 'Closing');
  assert.equal(
    dom2.el['status-message'].textContent,
    'Shutdown in progress; new operations cannot be started.',
  );
  assert.equal(dom2.el['merge-submit'].disabled, true);
});

test('stale picker successful reply after completed Verify leaves path, badge, and result intact', async () => {
  const openDeferred = createDeferred();
  const { doc, win, el } = createFakeDom();
  const tauri = createFakeTauri({
    open: () => openDeferred.promise,
    invoke: async (cmd, args) => {
      assert.equal(cmd, 'run_verify');
      return { bundle_path: args.bundlePath };
    },
  });

  app.mountUi({ document: doc, window: win, tauri });
  el['split-input-path'].value = '/original/input.bin';
  el['verify-bundle-path'].value = '/verified.chunks';

  const stalePick = el['split-pick-input'].trigger('click');
  await el['verify-submit'].trigger('click');

  assert.equal(el['status-badge'].textContent, 'Completed');
  assert.equal(el['status-message'].textContent, 'Verified bundle: /verified.chunks');

  openDeferred.resolve('/stale/replaced.bin');
  await stalePick;

  assert.equal(el['split-input-path'].value, '/original/input.bin');
  assert.equal(el['status-badge'].textContent, 'Completed');
  assert.equal(el['status-message'].textContent, 'Verified bundle: /verified.chunks');
});

test('stale picker failed reply after completed Verify leaves path, badge, and result intact', async () => {
  const openDeferred = createDeferred();
  const { doc, win, el } = createFakeDom();
  const tauri = createFakeTauri({
    open: () => openDeferred.promise,
    invoke: async (cmd, args) => {
      assert.equal(cmd, 'run_verify');
      return { bundle_path: args.bundlePath };
    },
  });

  app.mountUi({ document: doc, window: win, tauri });
  el['split-input-path'].value = '/existing/source.bin';
  el['verify-bundle-path'].value = '/verified.chunks';

  const stalePick = el['split-pick-input'].trigger('click');
  await el['verify-submit'].trigger('click');

  assert.equal(el['status-badge'].textContent, 'Completed');
  assert.equal(el['status-message'].textContent, 'Verified bundle: /verified.chunks');

  openDeferred.reject(new Error('Stale picker error should be ignored'));
  await stalePick;

  assert.equal(el['split-input-path'].value, '/existing/source.bin');
  assert.equal(el['status-badge'].textContent, 'Completed');
  assert.equal(el['status-message'].textContent, 'Verified bundle: /verified.chunks');
});

test('operation counter advances on valid Split and Merge submits, not on invalid inputs', async () => {
  // 1. Invalid Split submit does not advance counter, so a current open picker still applies.
  const currentOpen = createDeferred();
  const domInvalid = createFakeDom();
  const tauriInvalid = createFakeTauri({
    open: () => currentOpen.promise,
  });
  app.mountUi({ document: domInvalid.doc, window: domInvalid.win, tauri: tauriInvalid });
  domInvalid.el['split-input-path'].value = '';
  domInvalid.el['split-output-dir'].value = '/keep/out';
  const pickAfterInvalid = domInvalid.el['split-pick-input'].trigger('click');
  await domInvalid.el['split-submit'].trigger('click');
  assert.equal(domInvalid.el['status-badge'].textContent, 'Error');
  currentOpen.resolve('/selected/after_invalid.bin');
  await pickAfterInvalid;
  assert.equal(domInvalid.el['split-input-path'].value, '/selected/after_invalid.bin');

  // 2. Valid Split completion invalidates an earlier pending picker.
  const staleSplitPick = createDeferred();
  const domSplit = createFakeDom();
  const tauriSplit = createFakeTauri({
    open: () => staleSplitPick.promise,
    invoke: async (cmd, args) => {
      assert.equal(cmd, 'run_split');
      return { bundle_path: `${args.inputPath}.chunks`, reused_chunks: 0 };
    },
  });
  app.mountUi({ document: domSplit.doc, window: domSplit.win, tauri: tauriSplit });
  domSplit.el['split-input-path'].value = '/real/input.bin';
  domSplit.el['split-chunk-size'].value = '500';
  const pendingSplit = domSplit.el['split-pick-input'].trigger('click');
  await domSplit.el['split-submit'].trigger('click');
  assert.equal(domSplit.el['status-badge'].textContent, 'Completed');
  staleSplitPick.resolve('/stale/after_split.bin');
  await pendingSplit;
  assert.equal(domSplit.el['split-input-path'].value, '/real/input.bin');

  // 3. Valid Merge (including forced retry) invalidates an earlier pending picker.
  const staleMergePick = createDeferred();
  const domMerge = createFakeDom();
  let mergeCalls = 0;
  const tauriMerge = createFakeTauri({
    save: () => staleMergePick.promise,
    invoke: async (cmd, args) => {
      assert.equal(cmd, 'run_merge');
      mergeCalls += 1;
      if (!args.force) {
        throw {
          code: 'DestinationAlreadyExists',
          message: 'Exists',
          path: '/real/merged.bin',
        };
      }
      return { destination_path: args.outputPath };
    },
    ask: async () => true,
  });
  app.mountUi({ document: domMerge.doc, window: domMerge.win, tauri: tauriMerge });
  domMerge.el['merge-bundle-path'].value = '/real/merged.bin.chunks';
  domMerge.el['merge-output-path'].value = '/real/user_dest.bin';
  const pendingMerge = domMerge.el['merge-pick-output'].trigger('click');
  await domMerge.el['merge-submit'].trigger('click');
  assert.equal(mergeCalls, 2);
  assert.equal(domMerge.el['status-badge'].textContent, 'Completed');
  assert.equal(domMerge.el['status-message'].textContent, 'Merged file: /real/merged.bin');
  staleMergePick.reject(new Error('Stale save error after merge'));
  await pendingMerge;
  assert.equal(domMerge.el['merge-output-path'].value, '/real/user_dest.bin');
  assert.equal(domMerge.el['status-badge'].textContent, 'Completed');
  assert.equal(domMerge.el['status-message'].textContent, 'Merged file: /real/merged.bin');
});

test('invalid Verify preserves a pending picker', async () => {
  const openDeferred = createDeferred();
  let invokeCalls = 0;
  const { doc, win, el } = createFakeDom();
  const tauri = createFakeTauri({
    open: () => openDeferred.promise,
    invoke: async () => {
      invokeCalls += 1;
      return {};
    },
  });

  app.mountUi({ document: doc, window: win, tauri });
  el['verify-bundle-path'].value = '';
  el['split-input-path'].value = '/keep/existing.bin';

  const pendingPick = el['split-pick-input'].trigger('click');
  await el['verify-submit'].trigger('click');

  assert.equal(invokeCalls, 0);
  assert.equal(
    el['status-message'].textContent,
    'Invalid input: please choose a bundle folder to verify.',
  );

  openDeferred.resolve('/selected/after_invalid.bin ');
  await pendingPick;

  assert.equal(el['split-input-path'].value, '/selected/after_invalid.bin ');
});

test('invalid Merge preserves a pending picker', async () => {
  const openDeferred = createDeferred();
  let invokeCalls = 0;
  const { doc, win, el } = createFakeDom();
  const tauri = createFakeTauri({
    open: () => openDeferred.promise,
    invoke: async () => {
      invokeCalls += 1;
      return {};
    },
  });

  app.mountUi({ document: doc, window: win, tauri });
  el['merge-bundle-path'].value = '';
  el['split-input-path'].value = '/keep/existing.bin';

  const pendingPick = el['split-pick-input'].trigger('click');
  await el['merge-submit'].trigger('click');

  assert.equal(invokeCalls, 0);
  assert.equal(
    el['status-message'].textContent,
    'Invalid input: please choose a bundle folder to merge.',
  );

  openDeferred.resolve('/selected/after_invalid.bin ');
  await pendingPick;

  assert.equal(el['split-input-path'].value, '/selected/after_invalid.bin ');
});

test('zero Split size preserves a pending picker', async () => {
  const openDeferred = createDeferred();
  let invokeCalls = 0;
  const { doc, win, el } = createFakeDom();
  const tauri = createFakeTauri({
    open: () => openDeferred.promise,
    invoke: async () => {
      invokeCalls += 1;
      return {};
    },
  });

  app.mountUi({ document: doc, window: win, tauri });
  el['split-input-path'].value = '/valid/input.bin';
  el['split-chunk-size'].value = '0';
  el['split-output-dir'].value = '/keep/out';

  const pendingPick = el['split-pick-output'].trigger('click');
  await el['split-submit'].trigger('click');

  assert.equal(invokeCalls, 0);
  assert.equal(
    el['status-message'].textContent,
    'Invalid input: chunk size must be at least 1 MiB',
  );

  openDeferred.resolve('/selected/after_invalid.bin ');
  await pendingPick;

  assert.equal(el['split-output-dir'].value, '/selected/after_invalid.bin ');
});
