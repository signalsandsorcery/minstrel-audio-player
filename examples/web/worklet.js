// Runs Minstrel (Wayfinder + QOA + Cantrips + Aethergate) on the browser's AudioWorklet thread.
class MinstrelProcessor extends AudioWorkletProcessor {
  constructor({ processorOptions: { wasm } }) {
    super();
    this.wasm = new WebAssembly.Instance(new WebAssembly.Module(wasm)).exports;
    if (!this.wasm.start(sampleRate)) {
      throw new Error(`Minstrel failed to start at ${sampleRate} Hz`);
    }
    this.framesSinceMeter = 0;
    this.stayReport = this.wasm.stay_report();
    this.sceneReport = this.wasm.scene_report();
    this.charmReport = -1;
    this.port.onmessage = ({ data }) => {
      if (data.type === 'theme') this.wasm.trigger_theme(data.id);
      else if (data.type === 'stay') this.wasm.stay();
      else if (data.type === 'withdraw-stay') this.wasm.withdraw_stay();
      else if (data.type === 'gain') this.wasm.set_gain_db(data.db);
      else if (data.type === 'charm') this.wasm.set_charm_mode(data.mode);
      else if (data.type === 'charm-macro') this.wasm.set_charm_macro(data.index, data.value);
      else if (data.type === 'reset-charm-macros') this.wasm.reset_charm_macros();
      else if (data.type === 'original-mix') this.wasm.set_charm_original_mix(data.on);
      else if (data.type === 'latency') this.wasm.set_output_latency_frames(Math.round(data.seconds * sampleRate));
      else if (data.type === 'pause') this.wasm.set_paused(data.paused);
    };
  }

  process(_inputs, [output]) {
    const frames = output[0].length;
    this.wasm.process(frames);
    for (let c = 0; c < output.length; c++) {
      const ptr = this.wasm.output_ptr(c);
      if (ptr) {
        output[c].set(new Float32Array(this.wasm.memory.buffer, ptr, frames));
      } else {
        output[c].fill(0);
      }
    }
    // A scene request, a Stay and a withdrawal are each answered by the block that follows: `serial` changes
    // with every answer of its kind. The scene answer goes first, as the player acts on the request first.
    const state = () => ({
      held: Boolean(this.wasm.stay_held()),
      theme: this.wasm.current_theme(),
      pending: this.wasm.pending_theme(),
    });
    const scene = this.wasm.scene_report();
    if (scene !== this.sceneReport) {
      this.sceneReport = scene;
      this.port.postMessage({ type: 'scene', serial: scene >>> 8, code: scene & 0xff, ...state() });
    }
    const report = this.wasm.stay_report();
    if (report !== this.stayReport) {
      this.stayReport = report;
      this.port.postMessage({ type: 'stay', serial: report >>> 8, code: report & 0xff, ...state() });
    }
    // What is heard, whenever it changes: the engine can set a Charm aside by itself to keep the song playing.
    const badge = this.wasm.charm_badge();
    const tier = this.wasm.charm_quality_tier();
    if (badge * 4 + tier !== this.charmReport) {
      this.charmReport = badge * 4 + tier;
      this.port.postMessage({ type: 'charm', badge, tier });
    }
    this.framesSinceMeter += frames;
    if (this.framesSinceMeter >= sampleRate / 20) {
      this.port.postMessage({
        type: 'meters',
        peak: this.wasm.meter_peak(),
        rms: this.wasm.meter_rms(),
        theme: this.wasm.current_theme(),
        pending: this.wasm.pending_theme(),
      });
      this.framesSinceMeter = 0;
    }
    return true;
  }
}
registerProcessor('minstrel', MinstrelProcessor);
