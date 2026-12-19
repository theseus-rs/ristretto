/**
 * Browser Web Audio host receiving interleaved float32 PCM chunks and MIDI messages from the
 * Ristretto WASI runner's `HostBridgeDisplayBackend` audio bridge.
 */
export class DesktopAudioHost {
  private ctx: AudioContext | null = null;
  private nextStartTime = 0;
  private activeOscillators = new Map<number, { osc: OscillatorNode; gain: GainNode }>();

  private ensureContext(): AudioContext | null {
    if (typeof AudioContext === 'undefined') return null;
    if (!this.ctx) {
      try {
        this.ctx = new AudioContext();
        this.nextStartTime = this.ctx.currentTime;
      } catch {
        return null;
      }
    }
    if (this.ctx.state === 'suspended') {
      void this.ctx.resume().catch(() => {});
    }
    return this.ctx;
  }

  public unlock(): void {
    this.ensureContext();
  }

  public playPcm(sampleRate: number, channels: number, samples: Float32Array): void {
    const ctx = this.ensureContext();
    if (!ctx || channels <= 0 || samples.length === 0) return;
    const frames = Math.floor(samples.length / channels);
    if (frames <= 0) return;
    const rate = Math.max(8000, Math.min(96000, sampleRate || 22050));
    const buffer = ctx.createBuffer(channels, frames, rate);
    for (let ch = 0; ch < channels; ch++) {
      const channelData = buffer.getChannelData(ch);
      for (let i = 0; i < frames; i++) {
        channelData[i] = samples[i * channels + ch] ?? 0;
      }
    }
    const source = ctx.createBufferSource();
    source.buffer = buffer;
    source.connect(ctx.destination);
    const now = ctx.currentTime;
    const startAt = Math.max(now + 0.01, this.nextStartTime);
    source.start(startAt);
    this.nextStartTime = startAt + buffer.duration;
  }

  public handleMidi(message: Uint8Array): void {
    const ctx = this.ensureContext();
    if (!ctx || message.length < 2) return;
    const status = message[0] & 0xf0;
    const note = message[1] & 0x7f;
    const velocity = (message[2] ?? 0) & 0x7f;

    if (status === 0x90 && velocity > 0) {
      this.stopMidiNote(note);
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      osc.type = 'triangle';
      osc.frequency.value = 440 * Math.pow(2, (note - 69) / 12);
      gain.gain.value = (velocity / 127) * 0.18;
      osc.connect(gain);
      gain.connect(ctx.destination);
      osc.start();
      this.activeOscillators.set(note, { osc, gain });
    } else if (status === 0x80 || (status === 0x90 && velocity === 0)) {
      this.stopMidiNote(note);
    }
  }

  private stopMidiNote(note: number): void {
    const entry = this.activeOscillators.get(note);
    if (!entry) return;
    this.activeOscillators.delete(note);
    try {
      entry.osc.stop();
      entry.osc.disconnect();
      entry.gain.disconnect();
    } catch {
      /* Ignore already-stopped nodes. */
    }
  }

  public dispose(): void {
    for (const note of [...this.activeOscillators.keys()]) {
      this.stopMidiNote(note);
    }
    if (this.ctx) {
      void this.ctx.close().catch(() => {});
      this.ctx = null;
    }
  }
}
