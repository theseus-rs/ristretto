# Sound WAV Example

Demonstrates playing a PCM WAV (`.wav`) audio file from Java using `javax.sound.sampled` inside an
embedded [`ristretto_vm`](../../ristretto_vm) instance.

## What It Demonstrates

- Enabling the `java.desktop` JPMS module on an embedded VM with
  `ConfigurationBuilder::add_module("java.desktop")`
- Passing command-line arguments (the path to `test.wav`) to `VM::invoke_main`
- Exercising Ristretto's `javax.sound.sampled` intrinsics (`AudioSystem`, `AudioInputStream`,
  `AudioFormat`, `Mixer`, `DataLine.Info`, and `Clip`)

## Files

- [`src/main.rs`](src/main.rs) — Configures the embedded JVM with `java.desktop` and invokes
  `PlayWav` with `test.wav`
- [`PlayWav.java`](PlayWav.java) — Java program that inspects the WAV audio format, enumerates
  available mixers, opens a `Clip`, and plays the audio until completion
- [`PlayWav.class`](PlayWav.class) — Precompiled Java 25 class file loaded from the package
  directory
- [`test.wav`](test.wav) — Sample WAV file (440 Hz sine wave)

## Running the Example

From the workspace root:

```shell
cargo run -p sound_wav
```

Or from this directory:

```shell
cd examples/sound_wav
cargo run
```

If you modify [`PlayWav.java`](PlayWav.java), recompile it with `javac` (or `ristretto_javac`)
before running:

```shell
javac examples/sound_wav/PlayWav.java
```

## Expected Output

Output varies depending on the audio mixers available on your system:

```text
Playing: test.wav
Step 1: Getting AudioInputStream...
Step 2: Format: PCM_SIGNED 44100.0 Hz, 16 bit, mono, 2 bytes/frame, little-endian
  Encoding: PCM_SIGNED
  Sample Rate: 44100.0
  Sample Size: 16
  Channels: 1
  Frame Size: 2
Step 3: Getting MixerInfo...
  Found <N> mixer(s)
  ...
Step 4: Getting Mixer...
  Using mixer: ...
Step 5: Getting source line info...
Step 6a: Creating DataLine.Info...
...
Step 8: Opened clip
Step 9: Started playback
  Clip duration (microseconds): ...
  Waiting ...ms for playback...
Playback complete.
```

## Notes

- Requires `ristretto_vm`'s `audio` Cargo feature (enabled by default) and an available audio output
  device on the host.

## Media Attribution (`test.wav`)

The `test.wav` file is from the
[Free Sound Project](https://freesound.org/people/IykqiC0/sounds/180075/)
"Sine wave 440 Hz.wav" and is licensed under the Creative Commons 0 License.
