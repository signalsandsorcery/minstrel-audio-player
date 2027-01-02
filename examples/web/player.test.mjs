// What a page can rely on, with the real player: the WebAssembly build, and worklet.js for the messages.
//
//   cargo build -p minstrel-web --locked --target wasm32-unknown-unknown
//   node --test examples/web/player.test.mjs
//
// MINSTREL_WASM names another build.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { runInNewContext } from 'node:vm';
import { mustAsk, steer } from './steer.mjs';

const here = path => new URL(path, import.meta.url);
const wasm = readFileSync(
  process.env.MINSTREL_WASM ?? here('../../target/wasm32-unknown-unknown/debug/minstrel_web.wasm'),
);
const worklet = readFileSync(here('./worklet.js'), 'utf8');
const song = name => readFileSync(here(`../../crates/minstrel-engine/tests/${name}.sasplay`));

const FRAMES = 128;
/** The built-in piece at 8 kHz: three scenes that change at the bar, through a bridge of one bar. */
const RATE = 8000;
const BAR = (2 * RATE) / FRAMES;

const STAY = { heldChangeCancelled: 2, withdrawn: 4, alreadyHeld: 8 };
/** No scene. A song's first scene is 0, so 0 cannot say it. */
const NONE = -1;
const SCENE = { queued: 12, changeCancelled: 13, alreadyPlaying: 14, unknown: 15, inTransition: 18 };

/** The built-in piece, played by the worklet as a page plays it. */
function player() {
  const sent = [];
  let engine;
  let Processor;
  class Instance extends WebAssembly.Instance {
    constructor(module) {
      super(module);
      engine = this.exports;
    }
  }
  runInNewContext(worklet, {
    sampleRate: RATE,
    Float32Array,
    WebAssembly: { Module: WebAssembly.Module, Instance },
    AudioWorkletProcessor: class { port = { postMessage: data => sent.push(data) }; },
    registerProcessor: (_, made) => { Processor = made; },
  });
  const processor = new Processor({ processorOptions: { wasm } });
  const visited = [];
  let meters;
  return {
    visited,
    /** The last message about the level and the scene. */
    meters: () => meters,
    say: data => processor.port.onmessage({ data }),
    /** Plays `blocks` and gives back the answers that came, and the loudest sample. */
    play(blocks) {
      let peak = 0;
      for (let i = 0; i < blocks; i++) {
        const output = [new Float32Array(FRAMES), new Float32Array(FRAMES)];
        processor.process([], [output]);
        for (const sample of output[0]) peak = Math.max(peak, Math.abs(sample));
        const scene = engine.current_theme();
        if (visited.at(-1) !== scene) visited.push(scene);
      }
      const told = sent.splice(0);
      meters = told.findLast(({ type }) => type === 'meters') ?? meters;
      const answers = told.filter(({ type }) => type === 'scene' || type === 'stay').map(data => ({ ...data }));
      return { answers, peak };
    },
    pending: () => engine.pending_theme(),
  };
}

const scene = (serial, code, theme, pending, held = false) => ({ type: 'scene', serial, code, held, theme, pending });
const stay = (serial, code, theme, pending, held) => ({ type: 'stay', serial, code, held, theme, pending });

test('a request is answered once, by the next block, and the scene comes at the bar', () => {
  const page = player();
  page.play(BAR / 2);
  page.say({ type: 'theme', id: 2 });
  assert.deepEqual(page.play(1).answers, [scene(1, SCENE.queued, 1, 2)]);
  let waited = 1;
  while (page.pending() === 2 && waited <= BAR) {
    assert.deepEqual(page.play(1).answers, []);
    waited++;
  }
  // Half a bar was left, give or take the block in which the bar begins.
  assert.ok(Math.abs(waited - BAR / 2) <= 1, `${waited} blocks`);
  page.play(2 * BAR);
  assert.deepEqual(page.visited, [1, 2]);
});

test('the latest request wins, and only its scene is heard', () => {
  const page = player();
  page.play(4);
  page.say({ type: 'theme', id: 2 });
  assert.deepEqual(page.play(1).answers, [scene(1, SCENE.queued, 1, 2)]);
  page.say({ type: 'theme', id: 3 });
  assert.deepEqual(page.play(1).answers, [scene(2, SCENE.queued, 1, 3)]);
  page.play(3 * BAR);
  assert.deepEqual(page.visited, [1, 3]);
});

test('two requests before one block are one request: the later, with one answer', () => {
  const page = player();
  page.play(4);
  page.say({ type: 'theme', id: 2 });
  page.say({ type: 'theme', id: 3 });
  assert.deepEqual(page.play(8).answers, [scene(1, SCENE.queued, 1, 3)]);
});

test('a refused request leaves the one that waits alone', () => {
  const page = player();
  page.play(4);
  page.say({ type: 'theme', id: 2 });
  page.play(1);
  page.say({ type: 'theme', id: 9 });
  assert.deepEqual(page.play(1).answers, [scene(2, SCENE.unknown, 1, 2)]);
  page.play(3 * BAR);
  assert.deepEqual(page.visited, [1, 2]);
});

test('asking for the scene that plays takes a waiting change back', () => {
  const page = player();
  page.play(4);
  page.say({ type: 'theme', id: 2 });
  page.play(1);
  page.say({ type: 'theme', id: 1 });
  assert.deepEqual(page.play(1).answers, [scene(2, SCENE.changeCancelled, 1, NONE)]);
  page.say({ type: 'theme', id: 1 });
  assert.deepEqual(page.play(1).answers, [scene(3, SCENE.alreadyPlaying, 1, NONE)]);
  page.play(4 * BAR);
  assert.deepEqual(page.visited, [1]);
});

test('a change that has begun is finished, and a request during it is refused', () => {
  const page = player();
  page.play(4);
  page.say({ type: 'theme', id: 2 });
  page.play(1);
  for (let i = 0; i <= BAR && page.pending() === 2; i++) page.play(1);
  page.say({ type: 'theme', id: 3 });
  assert.deepEqual(page.play(1).answers, [scene(2, SCENE.inTransition, 2, NONE)]);
  page.play(4 * BAR);
  assert.deepEqual(page.visited, [1, 2], 'the refused request is not kept');
});

test('a Stay after a request in the same block takes it back, and can be withdrawn once', () => {
  const page = player();
  page.play(4);
  page.say({ type: 'theme', id: 2 });
  page.say({ type: 'stay' });
  assert.deepEqual(page.play(1).answers, [
    scene(1, SCENE.queued, 1, NONE, true),
    stay(1, STAY.heldChangeCancelled, 1, NONE, true),
  ]);
  page.say({ type: 'stay' });
  assert.deepEqual(page.play(1).answers, [stay(2, STAY.alreadyHeld, 1, NONE, true)]);
  page.say({ type: 'withdraw-stay' });
  assert.deepEqual(page.play(1).answers, [stay(3, STAY.withdrawn, 1, NONE, false)]);
});

test('a request made in a pause waits, and is answered when the music goes on', () => {
  const page = player();
  page.play(4);
  page.say({ type: 'pause', paused: true });
  page.play(BAR);
  page.say({ type: 'theme', id: 2 });
  assert.deepEqual(page.play(4 * BAR), { answers: [], peak: 0 });
  page.say({ type: 'pause', paused: false });
  assert.deepEqual(page.play(1).answers, [scene(1, SCENE.queued, 1, 2)]);
});

test('a value steers the music, and a wish made during a transition is not lost', () => {
  const page = player();
  const choose = steer();
  const TICK = 6; // blocks, about a tenth of a second
  let refused = 0;
  /** Says `value` until `done`, as the page does. */
  const until = (value, done) => {
    for (let i = 0; !done(); i++) {
      assert.ok(i < 400, 'it does not come');
      const wanted = choose(value, (TICK * FRAMES) / RATE) + 1;
      if (page.meters() && mustAsk(wanted, page.meters())) page.say({ type: 'theme', id: wanted });
      refused += page.play(TICK).answers.filter(({ code }) => code === SCENE.inTransition).length;
    }
  };
  until(0.1, () => page.meters());
  until(0.5, () => page.visited.at(-1) === 2);
  // The transition to the second scene has just begun.
  until(1, () => page.visited.at(-1) === 3);
  assert.ok(refused > 0, 'a request was refused on the way');
  // The game says nothing more.
  until(undefined, () => page.visited.at(-1) === 1);
  assert.deepEqual(page.visited, [1, 2, 3, 1]);
});

/** The exports alone, for a song from a file. */
function engine() {
  const { exports } = new WebAssembly.Instance(new WebAssembly.Module(wasm));
  const open = (bytes, startOver) => {
    const at = exports.alloc_bytes(bytes.length);
    new Uint8Array(exports.memory.buffer, at, bytes.length).set(bytes);
    const scenes = exports.start_sasplay_at_rate(at, bytes.length, startOver, 48000);
    exports.free_bytes(at, bytes.length);
    return scenes;
  };
  /** Plays until the song has ended, asking on the way, and gives back what was heard. */
  const listen = (most, ask = () => {}) => {
    const blocks = [];
    const visited = [];
    while (!exports.is_finished()) {
      assert.ok(blocks.length * FRAMES < most, 'the song does not end');
      ask(blocks.length);
      exports.process(FRAMES);
      blocks.push(new Float32Array(exports.memory.buffer, exports.output_ptr(0), FRAMES).slice());
      if (visited.at(-1) !== exports.current_theme()) visited.push(exports.current_theme());
    }
    const heard = new Float32Array(blocks.length * FRAMES);
    blocks.forEach((block, i) => heard.set(block, i * FRAMES));
    return { heard, visited };
  };
  return { ...exports, open, listen };
}

/** The place of the last sample that is not silence. */
const end = heard => heard.findLastIndex(sample => sample !== 0);

test('one Play goes through the whole song to its end, the same each time', () => {
  const once = () => {
    const player = engine();
    assert.equal(player.open(song('two-scenes'), false), 2);
    const { heard, visited } = player.listen(2_000_000);
    assert.deepEqual(visited, [player.theme_of_scene(0), player.theme_of_scene(1)]);
    assert.deepEqual([player.scene_report(), player.stay_report()], [0, 0], 'nobody asked for anything');
    player.process(FRAMES);
    const after = new Float32Array(player.memory.buffer, player.output_ptr(0), FRAMES);
    assert.ok(after.every(sample => sample === 0), 'silence after the end');
    return heard;
  };
  assert.ok(Buffer.from(once().buffer).equals(Buffer.from(once().buffer)));
});

test('one Stay plays the prepared passage once more, and the song goes on from there to its end', () => {
  // The artist's passage in this song: frames 96,000 to 192,000 of its first scene.
  const PASSAGE = 96_000;
  const plain = engine();
  plain.open(song('two-scenes'), false);
  const whole = plain.listen(2_000_000);

  const stayed = engine();
  stayed.open(song('two-scenes'), false);
  const answers = [];
  const longer = stayed.listen(2_000_000, block => {
    if (stayed.stay_report() !== (answers.at(-1) ?? 0)) answers.push(stayed.stay_report());
    // Once in the passage, and once more when it has come round.
    if (block === 800 || block === 1600) stayed.stay();
  });
  assert.deepEqual(answers, [(1 << 8) | 1, (2 << 8) | 7], 'held, then spent');
  assert.deepEqual(longer.visited, whole.visited);
  assert.equal(end(longer.heard) - end(whole.heard), PASSAGE);

  const turn = longer.heard.findIndex((sample, i) => sample !== whole.heard[i]);
  assert.ok(turn > 0);
  const rest = whole.heard.subarray(turn, end(whole.heard) + 1);
  assert.equal(rest.findIndex((sample, i) => sample !== longer.heard[turn + PASSAGE + i]), -1);
});

test('a song that starts over ends when it is asked to', () => {
  const player = engine();
  assert.equal(player.open(song('two-scenes-v1'), true), 2);
  const [first, second] = [player.theme_of_scene(0), player.theme_of_scene(1)];
  const { visited } = player.listen(1_000_000, block => {
    if (block === 1000) player.finish();
  });
  assert.ok(visited.length > 3, 'it came round');
  assert.ok(visited.every((scene, i) => scene === (i % 2 ? second : first)));
});

test('a file that is refused leaves the song that plays, and the request that waits', () => {
  const player = engine();
  player.open(song('two-scenes'), true);
  for (let i = 0; i < 100; i++) player.process(FRAMES);
  const other = player.theme_of_scene(1);
  player.trigger_theme(other);
  player.process(FRAMES);
  const before = player.scene_report();
  assert.equal(before & 0xff, SCENE.queued);
  assert.equal(player.open(new TextEncoder().encode('not a song'), true), 0);
  player.process(FRAMES);
  assert.deepEqual(
    [player.scene_count(), player.current_theme(), player.pending_theme(), player.scene_report()],
    [2, player.theme_of_scene(0), other, before],
  );
});

test('another song takes over, and no request goes with it', () => {
  const player = engine();
  player.open(song('two-scenes'), true);
  player.process(FRAMES);
  player.trigger_theme(player.theme_of_scene(1));
  assert.equal(player.open(song('two-scenes-v1'), true), 2);
  for (let i = 0; i < 4; i++) player.process(FRAMES);
  assert.equal(player.scene_report(), 0);
  assert.equal(player.current_theme(), player.theme_of_scene(0));
});

test('the first scene of a song can wait like any other, and no scene has a number of its own', () => {
  const player = engine();
  player.open(song('two-scenes'), false);
  assert.deepEqual([player.current_theme(), player.pending_theme()], [NONE, NONE], 'before the first block');
  const [first, second] = [player.theme_of_scene(0), player.theme_of_scene(1)];
  // The first scene lasts 3,000 blocks.
  for (let i = 0; i < 3100; i++) player.process(FRAMES);
  assert.deepEqual([player.current_theme(), player.pending_theme()], [second, NONE], 'the last scene leads to the end');
  player.trigger_theme(first);
  player.process(FRAMES);
  assert.deepEqual([player.scene_report() & 0xff, player.pending_theme()], [SCENE.queued, first]);
});

test('a page can say when the next scene comes, and who asked for it', () => {
  const BY = { nobody: 0, song: 1, listener: 2 };
  const player = engine();
  assert.deepEqual([player.pending_by(), player.pending_song_frame()], [BY.nobody, NONE], 'before the song is opened');
  player.open(song('two-scenes'), false);
  let blocks = 0;
  const play = () => { player.process(FRAMES); blocks++; };
  const pending = () => [player.pending_theme(), player.pending_by()];
  const heard = () => new Float64Array(player.memory.buffer, player.presentation_ptr(), 10)[6];
  const [first, second] = [player.theme_of_scene(0), player.theme_of_scene(1)];

  play();
  while (player.pending_by() === BY.nobody) play(); // advance past opening intro join clip into Scene 0
  assert.deepEqual(pending(), [second, BY.song]);
  const leaves = player.pending_song_frame();
  const left = leaves - heard();
  assert.ok(left > 0);
  for (let i = 0; i < 100; i++) play();
  assert.equal(player.pending_song_frame(), leaves, 'it does not move');
  assert.equal(leaves - heard(), left - 100 * FRAMES, 'and comes nearer');
  while (player.current_theme() === first) play();
  assert.ok(Math.abs(blocks * FRAMES - leaves) <= FRAMES, 'the scene changes there');

  // Here the song would end. The listener goes back instead.
  for (let i = 0; i < 300; i++) play();
  assert.deepEqual(pending(), [NONE, BY.song]);
  player.trigger_theme(first);
  play();
  assert.deepEqual(pending(), [first, BY.listener]);
  assert.ok(player.pending_song_frame() > blocks * FRAMES);
  player.finish();
  play();
  assert.deepEqual(pending(), [NONE, BY.listener], 'the end, asked for');
});
