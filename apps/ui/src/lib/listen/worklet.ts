/**
 * The AudioWorklet that plays along in a browser (player.ts): {@link Render} on the audio thread. Every
 * {@link TELL_EVERY} blocks it says which song position it plays at which output frame, to steer by.
 */
import { Render, handle, type FromWorklet, type ToWorklet } from './render';

// The worklet's globals, which TypeScript's DOM types don't have.
declare const sampleRate: number;
declare const currentFrame: number;
declare class AudioWorkletProcessor {
  readonly port: MessagePort;
}
declare function registerProcessor(name: string, processor: new () => AudioWorkletProcessor): void;

/** About a tenth of a second of 128-frame blocks. */
const TELL_EVERY = 32;

class Listen extends AudioWorkletProcessor {
  #render = new Render(sampleRate);
  #blocks = 0;

  constructor() {
    super();
    this.port.onmessage = ({ data }: MessageEvent<ToWorklet>) => handle(this.#render, data);
  }

  process(_inputs: Float32Array[][], outputs: Float32Array[][]) {
    const out = outputs[0];
    this.#render.render(out, currentFrame);
    const position = this.#render.position;
    if (++this.#blocks % TELL_EVERY === 0 && position !== null) {
      const told: FromWorklet = { frame: currentFrame + out[0].length, position };
      this.port.postMessage(told);
    }
    return true;
  }
}

registerProcessor('motif-listen', Listen);
