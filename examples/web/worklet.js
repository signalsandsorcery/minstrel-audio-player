// Runs Minstrel (Wayfinder + QOA + Cantrips + Aethergate) on the browser's AudioWorklet thread.
class MinstrelProcessor extends AudioWorkletProcessor {
  constructor({ processorOptions: { wasm } }) {
    super();
    this.wasm = new WebAssembly.Instance(new WebAssembly.Module(wasm)).exports;
    if (!this.wasm.start(sampleRate)) {
      throw new Error(`Minstrel failed to start at ${sampleRate} Hz`);
    }
    this.framesSinceMeter = 0;
    this.port.onmessage = ({ data }) => {
      if (data.type === 'theme') this.wasm.trigger_theme(data.id);
      else if (data.type === 'gain') this.wasm.set_gain_db(data.db);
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
    this.framesSinceMeter += frames;
    if (this.framesSinceMeter >= sampleRate / 20) {
      this.port.postMessage({
        type: 'meters',
        peak: this.wasm.meter_peak(),
        rms: this.wasm.meter_rms(),
      });
      this.framesSinceMeter = 0;
    }
    return true;
  }
}
registerProcessor('minstrel', MinstrelProcessor);
