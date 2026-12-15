// Drive the page's event loop with delayed HTTP replies and no audio device.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');
const { setImmediate: nextTurn } = require('node:timers/promises');

const source = fs.readFileSync(path.resolve(__dirname, '../../web/app.js'), 'utf8');
function section(start, end) {
  const first = source.indexOf(start);
  const last = source.indexOf(end, first);
  assert.ok(first >= 0 && last > first, start);
  return source.slice(first, last);
}

function element() {
  return {
    dataset: {}, children: [],
    append(...nodes) { this.children.push(...nodes); },
    replaceChildren() { this.children = []; },
    cloneNode: element, querySelectorAll: () => [],
    setAttribute() {}, removeAttribute() {}, addEventListener() {},
    showModal() { this.open = true; },
    close() { this.open = false; },
  };
}

function page(api) {
  const elements = new Map();
  const ctx = vm.createContext({
    api, epoch: 1, active: { id: 'A', status: 'paused' }, modelReady: true,
    autoplay: false, reference: null, versions: new Map(),
    player: {
      frontier: 0, chunks: [],
      append(start, end) { this.chunks.push([start, end]); this.frontier = end / 48000; },
      finish() { this.finished = true; },
    },
    $(id) {
      if (!elements.has(id)) elements.set(id, element());
      return elements.get(id);
    },
    t: (key, values) => values?.name ?? key, statusText: state => state,
    serverText: String, error(message) { if (message) assert.fail(message); },
    showGenerate() {}, showScoreActions() {}, drawTimeline() {}, showSong() {},
    showAudio() {}, mark() {}, loadHistory() {},
  });
  // Use the actual handlers without running the page's model setup.
  vm.runInContext([
    section('function changeState(', 'function metaText('),
    section('const SETTLED=', 'function openVersion('),
    section('async function control(', '$("form").addEventListener("submit"'),
    section('const deleteDialog=', '$("change-cover").onclick'),
  ].join('\n'), ctx);
  ctx.versions.set(ctx.active.id, ctx.active);
  ctx.changeState('paused');
  return ctx;
}

const json = data => ({ json: async () => data });
const status = (seq, status) => ({ event: 'status', seq, status });

test('a finished song stays deletable across pages while its PCM is still loading', async () => {
  let release;
  const delayed = new Promise(resolve => { release = resolve; });
  const ctx = page(async url => {
    if (url.endsWith('/events?since=0&progress=1')) {
      const events = Array.from({ length: 256 }, (_, i) => ({ event: 'plan', seq: i + 1 }));
      events[0] = status(1, 'running');
      events[255] = status(256, 'paused');
      return json({ status: 'complete', events });
    }
    if (url.endsWith('/events?since=256&progress=1')) {
      const audio = { event: 'audio', seq: 258, start: 0, end: 1 };
      return json({
        status: 'complete',
        events: [status(257, 'running'), audio, status(259, 'complete')],
      });
    }
    if (url.includes('/pcm?')) return { arrayBuffer: () => delayed };
    assert.equal(url, '/api/sessions/A');
    return json({ song: {} });
  });
  ctx.setTimeout = callback => callback();
  ctx.changeState('complete');
  const pending = ctx.watch(ctx.active, ctx.epoch, 0, true);
  await nextTurn();
  assert.equal(ctx.active.cursor, 257);
  assert.equal(ctx.active.status, 'complete');
  assert.equal(ctx.$('delete-song').disabled, false);
  release(new ArrayBuffer(8));
  await pending;
  assert.equal(ctx.player.finished, true);
});

test('a late response for a resumed song cannot change the next song', async () => {
  let reply;
  const ctx = page(() => new Promise(resolve => { reply = resolve; }));
  const pending = ctx.watch(ctx.active, ctx.epoch, 0, true);
  ctx.epoch++;
  ctx.active = { id: 'B' };
  ctx.changeState('complete');
  reply(json({ status: 'running', events: [] }));
  await pending;
  assert.equal(ctx.active.status, 'complete');
  assert.equal(ctx.$('delete-song').disabled, false);
});

test('Stop during PCM replay keeps the stopped state and loads each chunk once', async () => {
  let release;
  const delayed = new Promise(resolve => { release = resolve; });
  const audio = { event: 'audio', seq: 2, start: 0, end: 1 };
  const reads = [];
  const ctx = page(async url => {
    if (url.endsWith('/events?since=0&progress=1')) {
      return json({ status: 'paused', events: [status(1, 'running'), audio, status(3, 'paused')] });
    }
    if (url.endsWith('/stop')) return json({ status: 'stopped' });
    if (url.endsWith('/events?since=1&progress=1')) {
      return json({ status: 'stopped', events: [audio, status(3, 'paused'), status(4, 'stopped')] });
    }
    if (url.includes('/pcm?')) {
      const result = reads.length ? new ArrayBuffer(8) : delayed;
      reads.push(url);
      return { arrayBuffer: () => result };
    }
    assert.equal(url, '/api/sessions/A');
    return json({ song: {} });
  });
  const pending = ctx.watch(ctx.active, ctx.epoch, 0, true);
  await nextTurn();
  assert.equal(reads.length, 1);
  assert.equal(ctx.active.status, 'paused');
  await ctx.control('stop');
  assert.equal(ctx.active.status, 'stopped');
  await nextTurn();
  release(new ArrayBuffer(8));
  await pending;
  assert.equal(ctx.active.status, 'stopped');
  assert.equal(ctx.active.cursor, 4);
  assert.deepEqual(ctx.player.chunks, [[0, 1]]);
  assert.equal(ctx.player.finished, true);
});

function confirmDelete(ctx) {
  ctx.askDeleteSong(ctx.active.id, 'Current song');
  return ctx.$('delete-song-confirm').onclick();
}

for (const mode of ['track', 'preview']) {
  test('deletion waits for the current ' + mode + ' range and prevents the next one', async () => {
    let finishRead, finishDelete;
    const bytes = new Promise(resolve => { finishRead = resolve; });
    const removed = new Promise(resolve => { finishDelete = resolve; });
    const requests = [];
    const ctx = page(async url => {
      assert.match(url, /\/A\/pcm\?/);
      // Both mixes must use the same pending-read guard during deletion.
      assert.ok(url.includes('mix=' + mode));
      requests.push('read');
      return { arrayBuffer: () => bytes };
    });
    ctx.changeState('complete');
    ctx.changeLibrary = async (action, { id }) => {
      requests.push([action, id]);
      await removed;
    };
    ctx.showSongFull = () => {};
    ctx.displayVersion = version => { ctx.active = version; ctx.epoch++; };
    ctx.active.mix = mode;
    const loading = ctx.consume({ event: 'audio', start: 0, end: 960000 }, ctx.active, ctx.epoch);
    await nextTurn();
    const deleting = confirmDelete(ctx);
    await nextTurn();
    assert.deepEqual(requests, ['read']);
    finishRead(new ArrayBuffer(8));
    await nextTurn();
    assert.deepEqual(requests, ['read', ['delete_song', 'A']]);
    finishDelete();
    await Promise.all([loading, deleting]);
    assert.equal(ctx.active, null);
    assert.equal(requests.length, 2);
  });
}

test('a failed delete releases waiting reads and keeps the song playable', async () => {
  let rejectDelete;
  const removal = new Promise((_, reject) => { rejectDelete = reject; });
  const requests = [];
  const ctx = page(async url => {
    requests.push(url);
    return { arrayBuffer: async () => new ArrayBuffer(8) };
  });
  ctx.changeLibrary = () => removal;
  const errors = [];
  ctx.error = message => { if (message) errors.push(message); };
  const deleting = confirmDelete(ctx);
  const loading = ctx.consume({ event: 'audio', start: 0, end: 1 }, ctx.active, ctx.epoch);
  await nextTurn();
  assert.equal(requests.length, 0);
  rejectDelete(new Error('Access denied'));
  await Promise.all([deleting, loading]);
  assert.deepEqual(errors, ['Access denied']);
  assert.equal(ctx.$('delete-song').disabled, false);
  assert.equal(ctx.active.id, 'A');
  assert.deepEqual(ctx.player.chunks, [[0, 1]]);
});

test('switching songs during deletion allows the new song to load immediately', async () => {
  let finishDelete;
  const removal = new Promise(resolve => { finishDelete = resolve; });
  const ctx = page(async url => {
    assert.match(url, /\/B\/pcm\?/);
    return { arrayBuffer: async () => new ArrayBuffer(8) };
  });
  ctx.changeLibrary = () => removal;
  const deleting = confirmDelete(ctx);
  ctx.active = { id: 'B' };
  ctx.epoch++;
  await ctx.consume({ event: 'audio', start: 0, end: 1 }, ctx.active, ctx.epoch);
  assert.deepEqual(ctx.player.chunks, [[0, 1]]);
  finishDelete();
  await deleting;
  assert.equal(ctx.active.id, 'B');
  assert.equal(ctx.versions.has('A'), false);
});

test('history confirms deletion by ID without opening the orphan or clearing playback', async () => {
  const deleted = [];
  const ctx = page(async url => {
    assert.ok(url.startsWith('/api/sessions?'));
    return json({ sessions: [
      { id: 'B', title: 'Stranded', status: 'queued', orphaned: true, updated: 1 },
      { id: 'C', title: 'Waiting', status: 'queued', updated: 1 },
    ] });
  });
  Object.assign(ctx, {
    document: { createElement: element }, URLSearchParams, language: 'en',
    workspace: '', playlist: '', sort: 'liked', ICON: {}, THUMB: '',
    clock: () => '0:00', neighbour() {},
    changeLibrary(action, { id }) { deleted.push([action, id]); },
  });
  vm.runInContext(section('let historyTimer,', '$("history-query").oninput'), ctx);
  await ctx.loadHistory();
  const [orphan, waiting] = ctx.$('history-list').children;
  assert.equal(waiting.children.at(-1).className, 'song-rate');
  const remove = orphan.children.at(-1);
  remove.onclick();
  assert.equal(ctx.$('delete-song-message').textContent, 'Stranded');
  ctx.$('delete-song-cancel').onclick();
  await ctx.$('delete-song-confirm').onclick();
  assert.deepEqual(deleted, []);
  remove.onclick();
  await ctx.$('delete-song-confirm').onclick();
  assert.deepEqual(deleted, [['delete_song', 'B']]);
  assert.equal(ctx.active.id, 'A');
});

test('a finished song is deleted from its library row; one being made has no delete button', async () => {
  const deleted = [];
  const ctx = page(async url => {
    assert.ok(url.startsWith('/api/sessions?'));
    return json({ sessions: [
      { id: 'D', title: 'Done', status: 'complete', rating: 0, updated: 1 },
      { id: 'R', title: 'Running', status: 'running', rating: 0, updated: 1 },
    ] });
  });
  Object.assign(ctx, {
    document: { createElement: element }, URLSearchParams, language: 'en',
    workspace: '', playlist: '', sort: 'liked', ICON: {}, THUMB: '',
    clock: () => '0:00', neighbour() {},
    changeLibrary(action, { id }) { deleted.push([action, id]); },
  });
  vm.runInContext(section('let historyTimer,', '$("history-query").oninput'), ctx);
  await ctx.loadHistory();
  const [done, running] = ctx.$('history-list').children;
  assert.equal(done.children.at(-1).className, 'song-rate');
  const remove = done.children.at(-1).children.at(-1);
  assert.match(remove.className, /row-delete/);
  assert.equal(running.children.at(-1).children.some(button => /row-delete/.test(button.className || '')), false);
  remove.onclick();
  assert.equal(ctx.$('delete-song-message').textContent, 'Done');
  await ctx.$('delete-song-confirm').onclick();
  assert.deepEqual(deleted, [['delete_song', 'D']]);
});

test('song attribution follows saved options, including legacy Flash and uploaded references', () => {
  const ctx = page(() => assert.fail('source should not require a per-song request'));
  Object.assign(ctx, {
    document: {createElement: element},
    lastInfo: {model: 'yue2'},
    t: (key, values) => values ? 'Seed ' + values.seed : key,
  });
  vm.runInContext([
    section('function generationModel(', 'const BACKEND_NAMES='),
    section('function songSource(', '// Days the user folded away'),
  ].join('\n'), ctx);
  for (const [options, label] of [
    [{seed: 18}, 'Flash'],
    [{model: 'yue2'}, 'YuE2'],
    [{model: 'ace-step-1.0'}, 'ACE-Step 1.0'],
    [{model: 'ace-step-1.5', step_dit: 'turbo'}, 'ACE-Step 1.5'],
    [{upload: true}, 'library.uploaded'],
  ]) {
    assert.equal(ctx.songSource(options, true).textContent, label);
  }
  ctx.showSongSource({model: 'ace-step-1.5', step_dit: 'xl-sft', step_lm: '4B',
                      step_vae: 'scragvae', reference_id: 'upload', seed: 0});
  const tag = ctx.$('song-source').children[0];
  assert.equal(tag.textContent, 'ACE-Step 1.5 XL · SFT');
  assert.equal(tag.title, 'ACE-Step 1.5 XL · SFT · 4B LM · ScragVAE');
  assert.equal(ctx.$('seed').textContent, 'Seed 0');
  const styled = {model: 'flash', lora: {name: 'Studio', scale: 0.75}};
  const compact = ctx.songSource(styled, true);
  assert.equal(compact.dataset.lora, 'true');
  assert.equal(compact.textContent, 'Flash');
  assert.match(compact.title, /LoRA · Studio × 0.75/);
  assert.equal(ctx.songSource(styled).textContent, 'Flash · Studio × 0.75');
  assert.equal(ctx.songSource({model: 'flash'}).dataset.lora, undefined);
  ctx.showSongSource({upload: 'private.wav', seed: 123});
  assert.equal(ctx.$('song-source').children[0].textContent, 'library.uploaded');
  assert.equal(ctx.$('seed').textContent, '');
  ctx.showSongSource(null);
  assert.equal(ctx.$('song-source').children.length, 0);
});

test('stage counters follow the active song and never invent a percentage for automatic length', async () => {
  const ctx = page(async () => json({
    status: 'paused', events: [], progress: { stage: 'first_window', current: 128, total: 384 },
  }));
  await ctx.watch(ctx.active, ctx.epoch);
  assert.equal(ctx.$('progress-label').textContent, 'progress.first');
  assert.equal(ctx.$('progress-percent').textContent, '33%');
  ctx.active.progress = { stage: 'dit', current: 4, total: 8 };
  ctx.changeState('running');
  assert.equal(ctx.$('progress-label').textContent, 'DiT');
  assert.equal(ctx.$('progress-percent').textContent, '50%');
  ctx.active.progress = { stage: 'music', current: 750, total: null };
  ctx.showGenerationProgress();
  assert.equal(ctx.$('progress-count').textContent, '750');
  assert.equal(ctx.$('progress-percent').hidden, true);
  ctx.changeState('complete');
  assert.equal(ctx.$('generation-progress').hidden, true);
  ctx.active = { id: 'B' };
  ctx.changeState('running');
  assert.equal(ctx.$('generation-progress').hidden, true);
});

test('Generate audio from a transcribed score makes a cover, not an ABC Retake', () => {
  const ctx = vm.createContext({ active: null });
  vm.runInContext(section('let scoreShown=false;', 'function showScoreActions('), ctx);
  ctx.active = { options: { abc: true } };
  assert.equal(ctx.modelScore(), true);
  // An uploaded song's score is SheetSage2's.
  ctx.active = { options: { abc: true, upload: 'song.flac' } };
  assert.equal(ctx.modelScore(), false);
  // So is a generated song's when its model wrote no complete bar.
  ctx.active = { options: { abc: true } };
  vm.runInContext('scoreTranscribed=true', ctx);
  assert.equal(ctx.modelScore(), false);
});

test('portable generation inputs round-trip without local paths or automatic generation', () => {
  const ctx = vm.createContext({t: key => key});
  vm.runInContext(section('const INPUT_FILE_FORMAT=', 'function applyGenerationInputs('), ctx);
  const source = {caption:'Folk',lyrics:'[Verse] Hello',abc:false,music:true,streaming:false,
    seed:123,duration:280,max_duration:600,bpm:96,sampler:'ab3',steps:15,redo:16,
    concurrency:3,score_batch:4,cfg_scale:1,keyscale:'Eb major',timesignature:'4',
    flash_precision:'8-bit',loop_depth:3,fixed_window:true,folder:'/private/path'};
  const saved=ctx.generationInputFile(source);
  assert.equal(saved.version,1);
  assert.equal(saved.runtime.flash_precision,'8-bit');
  assert.equal(saved.runtime.loop_depth,3);
  assert.equal(saved.options.folder,undefined);
  assert.equal(saved.options.flash_precision,undefined);
  assert.equal(saved.options.streaming,false);
  assert.equal(saved.options.abc,false);
  const loaded=ctx.readGenerationInputFile(JSON.stringify(saved));
  assert.deepEqual(JSON.parse(JSON.stringify(loaded)),JSON.parse(JSON.stringify(saved.options)));
  assert.throws(()=>ctx.generationInputFile({...source,reference_id:'other'}),/inputs.direct_only/);
  assert.throws(()=>ctx.generationInputFile({...source,model:'yue2'}),/inputs.direct_only/);
  assert.throws(()=>ctx.readGenerationInputFile('not JSON'),/inputs.invalid/);
  assert.throws(()=>ctx.readGenerationInputFile(JSON.stringify({...saved,version:2})),/inputs.invalid/);
  assert.throws(()=>ctx.readGenerationInputFile(JSON.stringify({...saved,options:{...saved.options,streaming:'false'}})),/inputs.invalid/);
  assert.throws(()=>ctx.readGenerationInputFile(JSON.stringify({...saved,options:{...saved.options,duration:601}})),/inputs.invalid/);
});

test('plan inputs and LoRA round-trip by identity, without accepting a local path', () => {
  const ctx = vm.createContext({t: key => key});
  vm.runInContext(section('const INPUT_FILE_FORMAT=', 'function applyGenerationInputs('), ctx);
  const lora = {name:'Folk', sha256:'ab'.repeat(32), scale:0.75};
  const options = {caption:'Folk', lyrics:'', abc:false, music:true, streaming:true, seed:9,
    plan_caption:'Soft guitar', language:'zh', plan_caption_prompt:true,
    bpm:99.5, keyscale:'A minor', timesignature:'4', duration:90};
  const file = ctx.generationInputFile({...options, lora:{...lora, path:'/private/local'}});
  const text = JSON.stringify(file);
  assert.ok(!text.includes('/private'));
  const read = (source, adapter) => ctx.readGenerationInputFile(JSON.stringify(source), adapter);
  const result = read(file, {...lora, name:'Renamed'});
  assert.deepEqual(JSON.parse(JSON.stringify(result)), options);
  assert.throws(() => read(file), /inputs.lora/);
  assert.throws(() => read(file, {...lora, scale:1}), /inputs.lora/);
  assert.throws(() => read(file, {...lora, sha256:'00'.repeat(32)}), /inputs.lora/);
  for (const bad of [{scale:0}, {scale:2.1}, {name:'../unsafe'}, {sha256:'abc'}]) {
    assert.throws(() => read({...file, runtime:{model:'flash', lora:{...lora,...bad}}}), /inputs.invalid/);
  }
  const legacy = {...file, runtime:{model:'flash'}};
  assert.equal(read(legacy).seed,9);
  assert.throws(() => read(legacy,lora), /inputs.remove_lora/);
  for (const bad of [{language:'English'}, {plan_caption:'N/A'}, {plan_caption:'</think>'},
    {plan_caption_prompt:'false'}, {plan_caption:undefined}, {keyscale:'C\nbpm: 90'}]) {
    assert.throws(() => read({...legacy,options:{...options,...bad}}), /inputs.invalid/);
  }
});

test('a saved preview can be reused without changing the original session', () => {
  const ctx = vm.createContext({});
  vm.runInContext(section('function planOnly(', 'function modelScore(') +
    section('function versionInputs(', 'function saveGenerationInputs('), ctx);
  const session = {options:{caption:'Brief', abc:false, music:false, seed:7},
    plan:{caption:'Strings', language:'en, ko', bpm:100, duration:30, keyscale:'F major', timesignature:'3'}};
  const next = ctx.versionInputs(session);
  assert.equal(next.music,true);
  assert.equal(next.caption,'Brief');
  assert.equal(next.plan_caption,'Strings');
  assert.equal(next.language,'en');
  assert.equal(next.bpm,100);
  assert.equal(session.options.music,false);
  session.options.music=true;
  assert.equal(ctx.versionInputs(session),session.options);
});

test('audio Retake only forwards form durations when explicitly enabled', () => {
  const calls = [], errors = [];
  const field = value => ({value, reportValidity: () => true});
  const elements = {
    "retake": {},
    "retake-seed": {value: "27"},
    "cut": {value: "12.48"},
    "retake-use-duration": {checked: false},
    "form": {elements: {duration: field("280"), max_duration: field("600")}},
  };
  const ctx = vm.createContext({
    $: id => elements[id],
    t: key => key,
    active: {options: {abc: false}},
    control: (action, payload) => calls.push([action, JSON.parse(JSON.stringify(payload))]),
    error: message => errors.push(message),
  });
  vm.runInContext(section("function seedForRetake()", '$("score-audio").onclick'), ctx);
  elements.retake.onclick();
  assert.deepEqual(calls[0], ["retake", {seconds: 12.48, seed: 27}]);
  elements["retake-use-duration"].checked = true;
  elements.retake.onclick();
  assert.deepEqual(calls[1], ["retake", {seconds: 12.48, seed: 27, duration: 280, max_duration: 600}]);
  elements.form.elements.max_duration.value = "";
  elements.retake.onclick();
  assert.deepEqual(calls[2], ["retake", {seconds: 12.48, seed: 27, duration: 280}]);
  ctx.active.options.abc = true;
  elements.retake.onclick();
  assert.equal(calls.length, 3);
  assert.equal(errors.length, 1);
});
