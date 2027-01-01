// The worklet's Charm messages, with a stand-in for the engine: node --test examples/web/worklet.test.mjs
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { runInNewContext } from 'node:vm';

const source = readFileSync(new URL('./worklet.js', import.meta.url), 'utf8');

function start() {
  const engine = { mode: 0, bypass: false, shed: false, macros: {} };
  const sent = [];
  const exports = {
    start: () => true, process() {}, output_ptr: () => 0, meter_peak: () => 0, meter_rms: () => 0,
    stay_report: () => 0, scene_report: () => 0,
    set_charm_mode: mode => { engine.mode = mode; },
    set_charm_macro: (index, value) => { engine.macros[index] = value; return true; },
    reset_charm_macros: () => { engine.macros = {}; },
    set_charm_original_mix: on => { engine.bypass = on; },
    charm_badge: () => (engine.mode === 0 || engine.bypass ? 0 : engine.shed ? 2 : 1),
    set_output_latency_frames: frames => { engine.latency = frames; },
    charm_quality_tier: () => (engine.shed ? 3 : 0),
  };
  let Processor;
  runInNewContext(source, {
    sampleRate: 48000,
    WebAssembly: { Module: class {}, Instance: class { exports = exports; } },
    AudioWorkletProcessor: class { port = { postMessage: data => sent.push(data) }; },
    registerProcessor: (_, made) => { Processor = made; },
  });
  const processor = new Processor({ processorOptions: { wasm: null } });
  const block = () => {
    processor.process([], [[new Float32Array(128), new Float32Array(128)]]);
    return sent.splice(0).filter(({ type }) => type === 'charm').map(({ badge, tier }) => [badge, tier]);
  };
  return { engine, block, ask: data => processor.port.onmessage({ data }) };
}

test('what is heard is told once at the start and then at each change', () => {
  const { engine, block, ask } = start();
  assert.deepEqual(block(), [[0, 0]]);
  assert.deepEqual(block(), []);
  ask({ type: 'charm', mode: 1 });
  assert.deepEqual(block(), [[1, 0]]);
  assert.deepEqual(block(), []);
  ask({ type: 'original-mix', on: true });
  assert.deepEqual(block(), [[0, 0]]);
  assert.equal(engine.mode, 1, 'the Charm stays chosen');
  ask({ type: 'original-mix', on: false });
  assert.deepEqual(block(), [[1, 0]]);
});

test('the latency that the page says in seconds reaches the engine in frames', () => {
  const { engine, ask } = start();
  ask({ type: 'latency', seconds: 0.0213 });
  assert.equal(engine.latency, 1022);
});

test('a Charm that the engine sets aside by itself is told too', () => {
  const { engine, block, ask } = start();
  ask({ type: 'charm', mode: 3 });
  assert.deepEqual(block(), [[1, 0]]);
  engine.shed = true;
  assert.deepEqual(block(), [[2, 3]]);
  engine.shed = false;
  assert.deepEqual(block(), [[1, 0]]);
});

test('macro dial turns and resets reach the Charm runtime without interrupting playback', () => {
  const { engine, ask } = start();
  ask({ type: 'charm', mode: 4 });
  ask({ type: 'charm-macro', index: 0, value: 0.72 });
  ask({ type: 'charm-macro', index: 2, value: 0.35 });
  assert.deepEqual(engine.macros, { 0: 0.72, 2: 0.35 });
  ask({ type: 'reset-charm-macros' });
  assert.deepEqual(engine.macros, {});
});
