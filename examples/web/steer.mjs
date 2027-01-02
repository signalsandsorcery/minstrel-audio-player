// A game says one number, such as how dangerous it is right now, and the music follows. An example to copy and change, not a part
// of the player: every game needs settings of its own.

/**
 * Gives a function that takes the value (0 to 1, or undefined while the game says nothing) and the seconds since the last call, and
 * answers with the number of the scene to play, from 0.
 *
 * `edges`: where the next scene begins. `smooth`: seconds until a change counts for about two thirds; more of it passes over short fights.
 * `margin`: how far past an edge the value must go, so that one that trembles there does not change the scene each time.
 * `silence`: after so many seconds without a value the music goes to scene `rest`: a game that crashed must not leave its fight music on.
 */
export function steer({ edges = [1 / 3, 2 / 3], smooth = 2, margin = 0.06, silence = 10, rest = 0 } = {}) {
  let scene = rest, level, silent = 0;
  return (value, seconds) => {
    if (!Number.isFinite(value)) {
      silent += seconds;
      if (silent >= silence) { scene = rest; level = undefined; }
      return scene;
    }
    silent = 0;
    level = level === undefined ? value : level + (value - level) * (1 - Math.exp(-seconds / smooth));
    while (scene < edges.length && level >= edges[scene] + margin) scene++;
    while (scene > 0 && level < edges[scene - 1] - margin) scene--;
    return scene;
  };
}

/**
 * Whether the player must be asked for `wanted`: it neither plays nor comes next. Look again and again, not only when the wish
 * changes: a request during a transition is refused and not kept.
 */
export const mustAsk = (wanted, { theme, pending }) => wanted !== (pending >= 0 ? pending : theme);
