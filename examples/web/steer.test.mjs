// The slider's rules, without the player: node --test examples/web/steer.test.mjs
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { mustAsk, steer } from './steer.mjs';

const TICK = 0.1;
/** The scenes chosen, each time another one is, while `value(t)` is said ten times a second. */
function chosen(seconds, value, settings) {
  const choose = steer(settings);
  const scenes = [];
  for (let i = 0; i * TICK < seconds; i++) {
    const scene = choose(value(i * TICK), TICK);
    if (scenes.at(-1) !== scene) scenes.push(scene);
  }
  return scenes;
}

test('a value that rises and falls goes through the scenes and back', () => {
  assert.deepEqual(chosen(120, t => 0.5 - 0.5 * Math.cos((2 * Math.PI * t) / 120)), [0, 1, 2, 1, 0]);
});

test('a value that trembles at an edge changes nothing', () => {
  const trembles = t => 1 / 3 + (Math.round(t / TICK) % 2 ? 0.1 : -0.1);
  assert.deepEqual(chosen(60, trembles), [0]);
  assert.ok(chosen(60, trembles, { smooth: 0.001, margin: 0 }).length > 100, 'without the two settings it does');
});

test('more smoothing passes over a short fight', () => {
  const fight = t => (t >= 10 && t < 13 ? 0.95 : 0.1);
  assert.deepEqual(chosen(60, fight), [0, 1, 2, 1, 0]);
  assert.deepEqual(chosen(60, fight, { smooth: 8 }), [0]);
});

test('a game that goes silent is waited for, and then the music calms down', () => {
  const crash = after => t => (t < 30 ? 0.9 : t < 30 + after ? undefined : 0.9);
  assert.deepEqual(chosen(60, crash(5)), [2], 'back in time');
  assert.deepEqual(chosen(39, crash(99)), [2]);
  assert.deepEqual(chosen(60, crash(99)), [2, 0]);
  assert.deepEqual(chosen(60, t => (t < 30 ? 0.9 : NaN)), [2, 0], 'what is not a number is silence');
});

test('the player is asked for what neither plays nor comes next', () => {
  assert.equal(mustAsk(1, { theme: 1, pending: -1 }), false);
  assert.equal(mustAsk(2, { theme: 1, pending: -1 }), true);
  assert.equal(mustAsk(2, { theme: 1, pending: 2 }), false);
  assert.equal(mustAsk(1, { theme: 1, pending: 2 }), true, 'the change that waits is taken back');
});
